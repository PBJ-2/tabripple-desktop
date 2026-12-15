//! 페이지가 불러오는 웹 글꼴의 바이트를, 응답이 지나가는 길에서 복사해 코어의 메모리 저장소(`tabripple_core::hybrid::store::FontStore`)에 넣는다.
//! HTML 복사본이 다른 출처의 웹 글꼴(BBC·가디언·다음 Pretendard·Font Awesome CDN)과, 같은 페이지를 두 번째 얼릴 때의 글꼴을 담게 한다. **새 요청은 하지 않는다**: 이미 오가는 응답만 본다.
//!
//! 고른 길: CEF의 응답 거르개(`CefResponseFilter`). 대안이던 CDP `Fetch` 응답 단계 가로채기는 탭마다 `Fetch` 도메인을 켜야 하고, 글꼴 응답마다 요청이 컨트롤러의 답
//! (본문을 base64로 꺼내는 `getResponseBody`와 이어 주는 `continueRequest`, 왕복 둘)을 기다리며 멈춘다. 헤드리스 크롬(2026-11-25, 로컬 서버, 페이지당 글꼴 24개x80KB와 8개x400KB, 갈마들며 12번씩):
//! 크롬 전체 CPU가 한 번 불러올 때 85→93ms, 63→84ms로 늘었고(컨트롤러 쪽 base64 풀기는 빼고), 멈춘 시간은 가운데 1~2ms·최대 13~18ms였다(로컬에서도 그렇고, 컨트롤러가
//! 동결·화면 찍기로 바쁘면 더 길어진다). 같은 양을 거르개처럼 넘기는 비용(cef 크레이트가 입출력 칸을 Vec으로 옮기고 되돌리는 복사, 넘기기, `Recorder`에 모으기, 저장소 넣기)은
//! 한 번 불러올 때 약 0.7ms다. 거르개는 브라우저 프로세스의 입출력 스레드에서 지나가는 조각을 복사할 뿐 요청을 세우지 않고, 이 앱은 이미 모든 요청에 요청 처리기(`guard`)를 달고 있어
//! 길이 새로 생기지 않는다.
//!
//! 걸지 않는 경우: 글꼴 요청이 아니다, 저장소가 받지 않는다(HTML 복사본 끔·상한 0), 브라우저가 없는 요청(서비스 워커 등), 시크릿 창(저장 폴더가 없는 프로필),
//! 최상위 문서가 http(s)가 아니다. 사용자의 다른 크롬 프로필(작업공간이 그 프로필을 쓸 때도)은 디스크 프로필이라 기본 프로필처럼 건다. 응답 단계에서는 200이고 `no-store`가 아니며 내용 인코딩이 없고(있으면 받는 바이트가 풀린 본문이라 길이와 견줄 수 없다)
//! `Transfer-Encoding`이 없고 `Content-Length`가 꼭 하나이며(틀이 그 길이를 따를 응답) 그 길이가 하나의 상한 안이고, 거르개를 건 응답들의 길이 합이
//! 상한(`store::MAX_INFLIGHT`) 안일 때만 건다(`Recorder::start`). 그래도 본문이 그 길이를 넘으면 넘는 조각을 내보내지 않고 요청을 멈춘다(`pass_through`).
//!
//! 길이를 모르는 응답에 걸지 않는 까닭(CEF 156 `libcef/browser/net_service/response_filter_wrapper.cc`를 읽어 확인): 감싸개는 위쪽 본문이 읽힐 때마다 거르개를 부르고,
//! 내보낼 조각(64KiB 칸)은 앞 조각을 렌더러 쪽 관이 받아 갈 때까지 자기 줄(`pending_data_`)에 쌓는다. 렌더러가 읽지 않아도 위쪽 읽기는 멈추지 않으므로, 거르개를 건 응답은
//! 본문 전체가 브라우저 메모리에 쌓일 수 있다(거르개가 무엇을 하든). 길이를 알고 상한 안인 응답에만 걸면 그 양이 응답마다·전체로 묶인다
//! (조각마다 64KiB 칸을 잡으므로 아주 잘게 오는 본문은 몇 배가 될 수 있다: CEF 쪽 성질이고, 거르개를 걸지 않은 응답에는 없다).
//!
//! 본문이 끝났는지는 받은 바이트 수로 본다: CEF는 나갈 칸을 꽉 채운 뒤 본문 끝이 아니어도 빈 입력으로 한 번 더 부른다(`Filter`의 "Output buffer was filled" 갈래).
//! 그래서 빈 입력은 끝이 아니고, 받은 바이트가 `Content-Length`와 같을 때만 넣는다. 모자란 채 끝나면(끊긴 본문) 넣지 않는다.
use cef::*;
use std::sync::{Arc, Mutex};
use tabripple_core::hybrid::store::{FontStore, Recorder};

/// 요청 단계: 이 요청에 거르개를 걸 만한가. `cache_path`는 요청 문맥의 저장 폴더다(비었으면 시크릿).
pub fn wants(is_font: bool, accepting: bool, cache_path: &str, top_url: &str) -> bool {
    is_font && accepting && user_profile(cache_path) && (top_url.starts_with("https://") || top_url.starts_with("http://"))
}

/// 디스크 프로필인가: 저장 폴더가 있다(시크릿이 아니다).
pub fn user_profile(cache_path: &str) -> bool {
    !cache_path.is_empty()
}

/// 응답 단계: 모을 만한 응답이면 그 길이. `headers`는 응답 머리 전부다(이름, 값; 같은 이름이 여럿이면 여러 줄).
/// 200이고 `no-store`가 아니며 내용 인코딩이 없고(`identity`는 없는 것과 같다) `Content-Length`가 꼭 하나다.
/// `Transfer-Encoding`이 하나라도 있으면(값이 무엇이든) 걸지 않는다: 크로미움은 그때 청크 틀로 본문을 읽고 `Content-Length`를 따르지 않아, 본문이 그 길이를 넘을 수 있다.
/// `Content-Length`가 여러 줄이어도(값이 같아도) 틀이 모호하므로 걸지 않는다. 길이의 범위와 받는 중인 응답 합의 상한은 `Recorder::start`가 본다.
pub fn response_length(status: i32, headers: &[(String, String)]) -> Option<u64> {
    let values = |name: &'static str| headers.iter().filter(move |(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let no_store = values("cache-control").any(|v| v.to_ascii_lowercase().split(',').any(|d| d.trim() == "no-store"));
    let encoded = values("content-encoding").any(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "" | "identity"));
    let chunked = values("transfer-encoding").next().is_some();
    if status != 200 || no_store || encoded || chunked {
        return None;
    }
    let mut lengths = values("content-length");
    let (Some(n), None) = (lengths.next(), lengths.next()) else { return None };
    let n = n.trim();
    // 숫자만(부호·공백·여러 값은 받지 않는다)
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse::<u64>().ok()).flatten()
}

/// 거르개 한 번의 일: 들어온 만큼(나갈 자리만큼) 그대로 내보내고 같은 바이트를 모은다. (읽은 수, 쓴 수, 끝났는가)
/// 빈 입력은 본문의 끝일 수도, 나갈 칸이 찼을 때의 덤 호출일 수도 있다: 알려진 길이만큼 다 받았을 때만 넣는다(`Recorder::finish`). 어느 쪽이든 DONE을 돌려준다:
/// 감싸개는 본문 끝에서 DONE을 요구하고, 중간의 DONE은 다음 조각에서 NEED_MORE_DATA로 덮인다(감싸개는 ERROR만 보고 멈춘다).
/// 중간의 빈 호출 뒤 본문이 끝나면 감싸개가 빈 입력으로 다시 부르지 않을 수 있는데, 그때는 이미 받은 만큼으로 판단한 것이므로 빠지는 것이 없다.
///
/// `None`이면 거르개는 ERROR를 돌려준다(CEF가 그 요청을 멈춘다): 본문이 알려진 길이를 넘었다(`Recorder::feed`가 거절, 처음 한 번 로그). 넘는 조각은 내보내지 않으므로
/// 거르개를 지나 CEF 쪽에 쌓이는 양은 잡아 둔 몫(알려진 길이)을 넘지 않는다. 머리를 보고 틀이 길이를 따를 응답에만 걸므로(`response_length`) 보통은 일어나지 않는다.
pub fn pass_through(input: Option<&[u8]>, out: &mut [u8], rec: &mut Option<Recorder>) -> Option<(usize, usize, bool)> {
    match input {
        None | Some([]) => {
            if let Some(r) = rec.as_mut() {
                if r.violated() {
                    return None;
                }
                r.finish(FontStore::global());
            }
            Some((0, 0, true))
        }
        Some(data) => {
            let n = data.len().min(out.len());
            // 내보내기 전에 받아들인다: 길이를 넘는 조각은 내보내지 않는다
            if let Some(r) = rec.as_mut()
                && !r.feed(&data[..n])
            {
                return None;
            }
            out[..n].copy_from_slice(&data[..n]);
            Some((n, n, false))
        }
    }
}

/// 응답 머리 전부(이름, 값). 같은 이름이 여럿이면 여러 줄로(이름 하나만 묻는 `header_by_name`은 첫 값만 주어 `Transfer-Encoding`·겹친 `Content-Length`를 놓친다).
fn headers(response: &Response) -> Vec<(String, String)> {
    let mut map = CefStringMultimap::new();
    response.header_map(Some(&mut map));
    map.into_iter().flat_map(|(k, vs)| vs.into_iter().map(move |v| (k.clone(), v))).collect()
}

wrap_response_filter! {
    struct TeeFilter {
        rec: Arc<Mutex<Option<Recorder>>>,
    }

    impl ResponseFilter {
        fn init_filter(&self) -> i32 {
            1
        }

        fn filter(&self, data_in: Option<&mut Vec<u8>>, data_in_read: Option<&mut usize>, data_out: Option<&mut Vec<u8>>, data_out_written: Option<&mut usize>) -> ResponseFilterStatus {
            let Some(out) = data_out else { return ResponseFilterStatus::ERROR };
            let mut rec = self.rec.lock().unwrap_or_else(|e| e.into_inner());
            let Some((read, written, done)) = pass_through(data_in.as_deref().map(|v| v.as_slice()), out, &mut rec) else {
                // 본문이 알려진 길이를 넘었다: 그 조각을 내보내지 않고 멈춘다(잡아 둔 몫을 넘어 CEF 쪽에 쌓이지 않게)
                return ResponseFilterStatus::ERROR;
            };
            if let Some(r) = data_in_read {
                *r = read;
            }
            if let Some(w) = data_out_written {
                *w = written;
            }
            if done { ResponseFilterStatus::DONE } else { ResponseFilterStatus::NEED_MORE_DATA }
        }
    }
}

wrap_resource_request_handler! {
    pub struct FontTee {
        top: String,
    }

    impl ResourceRequestHandler {
        // 기본 구현은 0(CANCEL)이다: 요청을 그대로 계속한다(`guard::Passthrough`와 같다)
        fn on_before_resource_load(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn resource_response_filter(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, request: Option<&mut Request>, response: Option<&mut Response>) -> Option<ResponseFilter> {
            let (request, response) = (request?, response?);
            let length = response_length(response.status(), &headers(response))?;
            let url = CefString::from(&request.url()).to_string();
            let mime = CefString::from(&response.mime_type()).to_string();
            // 길이를 알고 상한 안일 때만 거르개를 건다: 아니면 거르개 없이 지나간다(CEF가 거르개 뒤에 쌓는 양이 묶이지 않는다)
            let rec = Recorder::start(&self.top, &url, &mime, Some(length))?;
            Some(TeeFilter::new(Arc::new(Mutex::new(Some(rec)))))
        }
    }
}

/// 요청 처리기 고르기(입출력 스레드, `guard::GuardRequestHandler::resource_request_handler`가 우리 주소가 아닌 요청에 부른다). 걸 만하면 글꼴을 모으는 처리기를 준다.
pub fn handler_for(browser: Option<&mut Browser>, request: Option<&mut Request>) -> Option<ResourceRequestHandler> {
    let is_font = request.is_some_and(|r| r.resource_type().get_raw() == ResourceType::FONT_RESOURCE.get_raw());
    let store = FontStore::global();
    if !is_font || !store.accepting() {
        return None;
    }
    let browser = browser?;
    // 요청 문맥의 저장 폴더: 비었으면 시크릿(`privacy::seed_file`과 같은 판단)
    let cache_path = browser.host().and_then(|h| h.request_context()).map(|c| CefString::from(&c.cache_path()).to_string()).unwrap_or_default();
    let top = browser.main_frame().map(|f| CefString::from(&f.url()).to_string()).unwrap_or_default();
    wants(is_font, store.accepting(), &cache_path, &top).then(|| FontTee::new(top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_font_requests_of_ordinary_http_pages_in_the_user_profile_are_teed() {
        let user = "/Users/x/Library/Application Support/TabRipple/Chromium";
        assert!(wants(true, true, user, "https://news.example/a"));
        assert!(!wants(false, true, user, "https://news.example/a"), "not a font");
        assert!(!wants(true, false, user, "https://news.example/a"), "store off");
        assert!(!wants(true, true, "", "https://news.example/a"), "incognito");
        assert!(wants(true, true, &format!("{user}/Default"), "https://news.example/a"));
        assert!(wants(true, true, &format!("{user}/Profile 1"), "https://news.example/a"), "another of the user's profiles");
        assert!(!wants(true, true, user, "tabripple://frozen/x") && !wants(true, true, user, "") && !wants(true, true, user, "file:///x"));
    }

    /// 길이를 알고 인코딩이 없는 200 응답만 거른다: 길이를 모르면(청크·HTTP/2에 길이 없음) 거르개가 붙지 않아 CEF가 거르개 뒤에 쌓는 양도 생기지 않는다.
    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn only_complete_cacheable_responses_of_known_length_are_filtered() {
        let len = |cc: &str, ce: &str, cl: &str| response_length(200, &h(&[("Cache-Control", cc), ("Content-Encoding", ce), ("Content-Length", cl)]));
        assert_eq!(response_length(200, &h(&[("content-length", "1234")])), Some(1234));
        assert_eq!(len("public, max-age=31536000", "identity", " 99 "), Some(99));
        assert_eq!(response_length(200, &h(&[("Content-Type", "font/woff2")])), None, "unknown length: no filter at all");
        assert_eq!(len("", "", ""), None);
        assert_eq!(len("", "", "12, 12"), None);
        assert_eq!(len("", "", "-1"), None);
        assert_eq!(len("", "gzip", "1234"), None, "a decoded body cannot be checked against the encoded length");
        assert_eq!(len("", "br", "1234"), None);
        assert_eq!(response_length(200, &h(&[("Content-Encoding", "identity"), ("content-encoding", "gzip"), ("Content-Length", "9")])), None, "any encoding line counts");
        assert_eq!(len("private, No-Store", "", "1234"), None);
        assert_eq!(response_length(200, &h(&[("Cache-Control", "public"), ("Cache-Control", "no-store"), ("Content-Length", "9")])), None);
        assert!([206, 304, 404].iter().all(|&s| response_length(s, &h(&[("Content-Length", "1234")])).is_none()));
        // 틀이 길이를 따르지 않을 수 있는 응답: `Transfer-Encoding`이 있으면(값이 무엇이든, 대소문자 무관) 크로미움은 청크 틀로 읽고 본문이 길이를 넘을 수 있다
        for te in ["chunked", "identity", "gzip, chunked", ""] {
            assert_eq!(response_length(200, &h(&[("Transfer-Encoding", te), ("Content-Length", "100")])), None, "Transfer-Encoding: {te:?}");
            assert_eq!(response_length(200, &h(&[("Content-Length", "100"), ("transfer-encoding", te)])), None);
        }
        // `Content-Length`가 여러 줄이면 값이 같아도 걸지 않는다
        assert_eq!(response_length(200, &h(&[("Content-Length", "100"), ("Content-Length", "100")])), None);
        assert_eq!(response_length(200, &h(&[("Content-Length", "100"), ("content-length", "200")])), None);
        // 범위와 합의 상한은 `Recorder::start`가 본다
        assert!(Recorder::start("https://a.test/", "https://a.test/f", "", Some(16 * 1024 * 1024)).is_none());
    }

    /// 머리가 맞는 `n`바이트 WOFF2.
    fn woff2(n: usize) -> Vec<u8> {
        let mut b = b"wOF2\0\x01\0\0".to_vec();
        b.extend_from_slice(&(n as u32).to_be_bytes());
        b.extend_from_slice(&[0, 1, 0, 0]);
        b.resize(n, 0x5a);
        b
    }

    /// 거르개는 바이트를 바꾸지 않고 그대로 내보내며(나갈 자리가 작으면 그만큼만 읽는다), 알려진 길이만큼 다 받은 뒤의 빈 입력에서 저장소에 넣는다.
    /// 나갈 칸이 찬 뒤 CEF가 본문 끝 전에 부르는 빈 입력에서는 넣지 않는다(앞부분만 담기지 않는다).
    #[test]
    fn the_filter_passes_bytes_through_unchanged_and_stores_only_the_complete_body() {
        let top = "https://fonttee.test/";
        let url = "https://cdn.fonttee.test/a.woff2";
        let body = woff2(100);
        let mut rec = Recorder::start(top, url, "font/woff2", Some(100));
        assert!(rec.is_some());
        let mut out = [0u8; 64];
        assert_eq!(pass_through(Some(&body[..80]), &mut out, &mut rec), Some((64, 64, false)));
        assert_eq!(&out[..], &body[..64]);
        // 나갈 칸이 찼다: CEF가 빈 입력으로 한 번 더 부른다(본문 끝이 아니다)
        assert_eq!(pass_through(None, &mut out, &mut rec), Some((0, 0, true)));
        assert!(FontStore::global().get(top, url).is_none(), "a prefix is never published");
        assert_eq!(pass_through(Some(&body[64..80]), &mut out, &mut rec), Some((16, 16, false)));
        assert_eq!(pass_through(Some(&body[80..]), &mut out, &mut rec), Some((20, 20, false)));
        assert_eq!(&out[..20], &body[80..]);
        assert_eq!(pass_through(None, &mut out, &mut rec), Some((0, 0, true)));
        assert_eq!(FontStore::global().get(top, url).map(|(_, b)| b.to_vec()), Some(body.clone()));

        // 끊긴 본문(모자란 채 끝): 넣지 않는다
        let cut = "https://cdn.fonttee.test/cut.woff2";
        let mut rec = Recorder::start(top, cut, "font/woff2", Some(100));
        assert_eq!(pass_through(Some(&body[..99]), &mut out, &mut rec), Some((64, 64, false)));
        assert_eq!(pass_through(Some(&body[64..99]), &mut out, &mut rec), Some((35, 35, false)));
        assert_eq!(pass_through(None, &mut out, &mut rec), Some((0, 0, true)));
        drop(rec);
        assert!(FontStore::global().get(top, cut).is_none());

        // 모으지 않는 응답도 그대로 지나간다
        let mut none = None;
        assert_eq!(pass_through(Some(b"xyz"), &mut out, &mut none), Some((3, 3, false)));
        assert_eq!(&out[..3], b"xyz");
        assert_eq!(pass_through(None, &mut out, &mut none), Some((0, 0, true)));
    }

    /// 본문이 알려진 길이를 넘으면(머리로 거르지 못한 틀 위반) 넘는 조각을 내보내지 않고 거르개가 ERROR로 요청을 멈춘다:
    /// 거르개를 지나 내보낸 바이트가 잡아 둔 몫(알려진 길이)을 넘지 않고, 저장소에도 넣지 않는다.
    #[test]
    fn a_body_running_past_its_declared_length_is_stopped_within_the_reservation() {
        let top = "https://fonttee-over.test/";
        let url = "https://cdn.fonttee-over.test/a.woff2";
        let body = woff2(200);
        let mut rec = Recorder::start(top, url, "font/woff2", Some(100));
        let mut out = [0u8; 64];
        let mut sent = 0;
        let mut stopped = false;
        for chunk in body.chunks(30) {
            match pass_through(Some(chunk), &mut out, &mut rec) {
                Some((_, w, _)) => sent += w,
                None => {
                    stopped = true;
                    break;
                }
            }
        }
        assert!(stopped, "the filter stops the response");
        assert!(sent <= 100, "never more than the reserved length passes through ({sent})");
        assert_eq!(pass_through(None, &mut out, &mut rec), None, "the end of a violating body is an error too, not a publish");
        assert!(FontStore::global().get(top, url).is_none());
    }
}
