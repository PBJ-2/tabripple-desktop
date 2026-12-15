//! 동결 화면 응답기: 주소를 받아 HTTP 모양 응답을 만든다. 엔진과 무관하다
//! (제품: CEF 스킴 핸들러가 `respond`를 부른다 / 테스트: CDP `Fetch` 가로채기가 부른다).
use crate::frozen_page;
use crate::frozen_url::{self, Parsed};
use crate::hybrid::package;
use crate::store::Store;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// 동결 화면이 서버에 알리는 사건. 어느 탭인지는 id로 컨트롤러가 찾는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteEvent {
    /// 링크가 아닌 곳을 눌렀다.
    Revive { id: String },
    /// 이미지가 없는 구간 가까이로 스크롤했다.
    Gap { id: String },
    /// 사본 화면의 "이 탭 재우지 않기"를 눌렀다: 되살리고 앞으로 얼리지 않는다.
    /// `tab`은 요청을 보낸 탭(앱의 스킴 핸들러가 아는 브라우저의 대상 id)이다. 한 복사본을 여러 창이 보여 줄 수 있어 복사본 id만으로는 어느 탭인지 알 수 없다.
    /// 요청한 탭을 모르고 요청이 온 때 그 복사본을 보는 탭이 하나뿐이 아니었다면 None이다: 그때는 아무 탭에도 적용하지 않는다.
    Keep { id: String, tab: Option<String> },
}

/// 복사본 id를 받아, 요청을 보낸 탭을 모를 때 그 복사본을 지금 보여 주는 탭이 하나뿐이면 그 탭의 대상 id를 돌려주는 조회.
type SoleHolder = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct FrozenSite {
    base: String,
    store: Arc<Store>,
    events: UnboundedSender<SiteEvent>,
    /// 설정 `hybrid_copy_display`(기본 켬): 통과한 HTML 복사본을 동결 화면으로 연다(`Settings::hybrid_copy_display`).
    display: AtomicBool,
    /// 검증 중인 HTML 복사본(숨은 대상이 한 번 읽고 가는 메모리 속 정제본). 토큰은 추측할 수 없고 짧게 산다. 디스크에는 아무것도 쓰지 않는다.
    verify: Mutex<HashMap<String, Verification>>,
    /// 복사본별 HTML 판의 전체 점검 결과(이 프로세스가 사는 동안): 목록에 적힌 모든 파일이 열리고 길이·해시가 맞는지(`package::check`)는 복사본마다 한 번만 본다.
    /// 깨진 것으로 드러난 복사본은 다시 열어 보지 않고 이미지 복사본을 낸다.
    html_verdict: Mutex<HashMap<String, bool>>,
    sole_holder: OnceLock<SoleHolder>,
}

/// 점검 결과를 기억하는 복사본 수의 한도(넘으면 비운다: 다시 점검하면 그만이다).
const VERDICTS_MAX: usize = 4096;

/// 검증 대상이 읽을 정제본: 문서(한 번만 내준다)와 자원(id → 종류, 바이트).
struct Verification {
    copy: String,
    doc: Vec<u8>,
    doc_served: bool,
    files: HashMap<String, (String, Vec<u8>)>,
    expires: Instant,
}

/// 검증 토큰이 살아 있는 최대 시간(검증은 5초에 포기하고, 끝나면 바로 닫는다).
const VERIFY_TOKEN_TTL: Duration = Duration::from_secs(15);
/// 한꺼번에 열어 둘 검증 토큰의 수(검증은 전역으로 하나씩이다).
const VERIFY_TOKENS_MAX: usize = 4;

/// 동결 탭 제목에 표지를 붙이던 때 저장된 HTML 복사본은 `<head>`의 `<title>`에 `⏸ `가 박혀 있다. 지금은 표지를 쓰지 않으므로 보여 줄 때 벗긴다(무결성 검사를 통과한 문서만 온다).
fn strip_legacy_title_mark(doc: &mut String) {
    let lead = format!("<title>{} ", crate::frozen_mark::MARK);
    let head_end = doc.find("</head>").unwrap_or(0);
    if let Some(at) = doc[..head_end].find(&lead) {
        doc.replace_range(at + "<title>".len()..at + lead.len(), "");
    }
}

/// HTML 복사본 응답의 CSP. 스크립트·연결·프레임·객체·양식 전송은 모두 막고, 그림·글꼴·스타일은 **이 복사본의 자원 경로**(`prefix`)에서만 받는다.
/// 인라인 `style` 속성만 허용한다(주소는 이미 자원 id로 바뀌어 있다). `base_uri`는 동결 화면 주소로 문서를 직접 내줄 때(`<base>`를 우리가 넣는다)만 같은 경로로 연다.
/// `style_nonce`가 있으면 그 nonce가 붙은 인라인 `<style>`만 더 허용한다: 동결 화면으로 내줄 때 우리가 넣는 "이 탭 재우지 않기" 단추의 스타일(`frozen_page::html_keep_chip`).
/// 정제본에는 인라인 `<style>`이 없고(모두 CSS 자원으로 바뀐다), nonce는 응답마다 새로 만든 추측할 수 없는 값이다.
pub fn hybrid_csp(prefix: &str, base_uri: bool, style_nonce: Option<&str>) -> String {
    let base = if base_uri { prefix } else { "'none'" };
    let nonce = style_nonce.map(|n| format!(" 'nonce-{n}'")).unwrap_or_default();
    format!(
        "default-src 'none'; img-src {prefix}; font-src {prefix}; style-src {prefix}{nonce}; style-src-attr 'unsafe-inline'; script-src 'none'; connect-src 'none'; frame-src 'none'; \
object-src 'none'; media-src 'none'; worker-src 'none'; manifest-src 'none'; form-action 'none'; base-uri {base}; frame-ancestors 'none'"
    )
}

/// HTML 복사본의 자원 응답(그림·글꼴·스타일시트)의 CSP: 이 응답을 주소로 직접 열어도 아무것도 실행하거나 불러오지 못한다(SVG의 스크립트 포함).
const HYBRID_RESOURCE_CSP: &str = "default-src 'none'; sandbox; frame-ancestors 'none'";

/// 동결 화면·자리표시 화면의 CSP. 스크립트·플러그인·프레임·연결(fetch·XHR·WebSocket)·양식 전송은 모두 막고,
/// 그림(같은 스킴의 타일과 탭 아이콘으로 쓰는 원래 사이트의 아이콘)과 인라인 스타일, 문서에 넣은 `data:` 글꼴(글자 층의 폭 맞춤 글꼴 `frozen_page::FIT_FONT`)만 연다.
/// 다른 페이지가 이 화면을 프레임에 넣지 못한다.
/// `data:` 그림: 보이는 탭을 복사본으로 바꿀 때 복사본의 그림이 오기 전부터 교체 직전의 화면을 보이는 그림이다(`js::SWAP_IN`, 격리 세계가 넣는다).
/// 그 주소는 넣는 즉시 불러와져 첫 그림에 함께 그려진다(같은 스킴의 주소는 그 뒤에 온다). 스크립트가 없는 화면이라 `data:` 그림으로 할 수 있는 일은 그림을 보이는 것뿐이다.
pub const PAGE_CSP: &str =
    "default-src 'none'; img-src tabripple: https: http: data:; font-src data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

/// 보관함의 CSP: 그림은 없고(원래 사이트 아이콘을 불러오지 않는다), 검색 양식만 같은 스킴으로 보낼 수 있다.
/// `'self'` 대신 스킴 출처(`tabripple:`)를 쓴다: 크로미움의 `'self'` 비교는 포트가 없는 사용자 지정 스킴에서 기대와 다를 수 있다.
pub const ARCHIVE_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; form-action tabripple:; base-uri 'none'; frame-ancestors 'none'";

/// 모든 `tabripple://` 응답에 붙이는 보안 머리글. 웹 페이지가 이 응답을 프레임·그림·스크립트로 끌어 쓰지 못하게 하고(`frame-ancestors`, XFO, CORP),
/// 여기서 웹으로 나가는 요청에 주소(`?u=` 원래 주소, 복사본 id)가 Referer로 따라가지 않게 한다.
pub fn security_headers(csp: &str) -> Vec<(String, String)> {
    [
        ("Content-Security-Policy", csp),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

impl Response {
    /// 같은 이름의 머리글을 모두 지우고 하나로 둔다.
    pub fn set_header(&mut self, name: &str, value: &str) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.to_string()));
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub(crate) fn resp(status: u16, content_type: Option<&str>, cache: &str, body: Vec<u8>) -> Response {
    let mut headers = vec![("Cache-Control".to_string(), cache.to_string())];
    headers.extend(security_headers(PAGE_CSP));
    if let Some(ct) = content_type {
        headers.push(("Content-Type".to_string(), ct.to_string()));
    }
    Response { status, headers, body }
}

pub(crate) fn redirect(to: &str) -> Response {
    let mut r = resp(302, None, "no-store", Vec::new());
    r.headers.push(("Location".to_string(), to.to_string()));
    r
}

impl FrozenSite {
    pub fn new(base: &str, store: Arc<Store>, events: UnboundedSender<SiteEvent>) -> FrozenSite {
        FrozenSite {
            base: base.to_string(),
            store,
            events,
            display: AtomicBool::new(false),
            verify: Mutex::new(HashMap::new()),
            html_verdict: Mutex::new(HashMap::new()),
            sole_holder: OnceLock::new(),
        }
    }

    /// 컨트롤러가 붙이는 조회(한 번만). 요청한 탭을 모르는 "재우지 않기" 요청이 온 그 순간에 보는 탭이 하나뿐이었는지 가리는 데 쓴다.
    pub fn set_sole_holder(&self, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        let _ = self.sole_holder.set(Box::new(f));
    }

    /// 이 복사본의 HTML 판을 낼 수 있는가(통과로 적혀 있고, 목록의 문서·자원이 **모두** 열리며 길이·해시가 맞다). 아니면 None이라 이미지 복사본이 나간다.
    /// 전체 점검(모든 파일 복호화)은 복사본마다 한 번만 한다. 깨진 것이 드러나면 색인에서도 통과를 거두고 이후 요청은 점검 없이 바로 거절한다.
    fn eligible(&self, id: &str) -> Option<crate::hybrid::Manifest> {
        let known = self.html_verdict.lock().unwrap().get(id).copied();
        if known == Some(false) {
            return None;
        }
        if known == Some(true) {
            // 이미 전체를 점검했다: 색인과 목록만 다시 본다(문서·자원은 낼 때마다 길이·해시를 다시 확인한다)
            let m = package::manifest(&self.store, id).filter(|m| m.accepted && self.store.meta(id).and_then(|x| x.hybrid).is_some_and(|h| h.accepted));
            if m.is_none() {
                // 목록이 열리지 않는다(없다, 깨졌다, 색인이 통과를 거뒀다): 통과 기억을 거두어 다음 요청이 전체 점검을 다시 하게 한다
                self.forget(id);
            }
            return m;
        }
        match package::check(&self.store, id) {
            package::Check::NotPublished => None,
            package::Check::Usable(m) => {
                self.remember(id, true);
                Some(m)
            }
            // 지금 읽지 못했을 뿐이다: 이번 요청은 이미지 복사본이지만 깨진 것으로 적거나 판정을 굳히지 않는다(다음 요청이 다시 본다)
            package::Check::Unreadable => None,
            package::Check::Broken => {
                self.remember(id, false);
                package::mark_broken(&self.store, id);
                crate::trace::log("hybrid: a stored html copy failed its integrity check; the image copy is used");
                None
            }
        }
    }

    fn remember(&self, id: &str, ok: bool) {
        let mut v = self.html_verdict.lock().unwrap();
        if v.len() >= VERDICTS_MAX {
            v.clear();
        }
        v.insert(id.to_string(), ok);
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// 통과한 HTML 복사본을 동결 화면으로 열지 정한다(`Settings::hybrid_copy_display`).
    pub fn set_display(&self, on: bool) {
        self.display.store(on, Ordering::SeqCst);
    }

    /// 검증할 정제본을 메모리에 올리고 토큰을 돌려준다. 검증 대상은 `<base><복사본 id>/v/<토큰>/index`를 연다(자원은 같은 경로 아래 id로).
    /// 한도(`VERIFY_TOKENS_MAX`)를 넘으면 가장 오래된 것부터 닫는다.
    pub(crate) fn open_verification(&self, copy: &str, doc: Vec<u8>, files: Vec<(String, String, Vec<u8>)>) -> String {
        let token = crate::util::new_id();
        let mut map = self.verify.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, v| v.expires > now);
        while map.len() >= VERIFY_TOKENS_MAX {
            let oldest = map.iter().min_by_key(|(_, v)| v.expires).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => map.remove(&k),
                None => break,
            };
        }
        let files = files.into_iter().map(|(id, mime, b)| (id, (mime, b))).collect();
        map.insert(token.clone(), Verification { copy: copy.to_string(), doc, doc_served: false, files, expires: now + VERIFY_TOKEN_TTL });
        token
    }

    /// 검증이 끝났다: 토큰을 닫고 메모리의 정제본(문서, 자원)을 돌려준다. 이미 닫혔거나 시간이 지나 없으면 None.
    pub(crate) fn take_verification(&self, token: &str) -> Option<(Vec<u8>, Vec<(String, String, Vec<u8>)>)> {
        let v = self.verify.lock().unwrap().remove(token)?;
        Some((v.doc, v.files.into_iter().map(|(id, (mime, b))| (id, mime, b)).collect()))
    }

    /// 검증 대상이 읽는 경로의 접두사(`/`로 끝난다). `zoom`: 복사본이 보일 확대 단계(`Meta::zoom`). 검증 대상도 그 단계의 호스트에서 열어야
    /// 사용자에게 보일 HTML 복사본과 같은 배율로 그려진다(확대는 호스트별이다).
    pub(crate) fn verification_prefix(&self, copy: &str, token: &str, zoom: Option<u32>) -> String {
        format!("{}{copy}/v/{token}/", frozen_url::zoom_base(&self.base, zoom))
    }

    /// 이 주소가 검증 대상이 읽는 경로인가(앱의 스킴 핸들러가 탭 없는 요청 중 이것만 내주려고 묻는다). 토큰이 살아 있는지는 응답할 때 본다.
    pub fn is_verification_url(&self, url: &str) -> bool {
        frozen_url::parse(&self.base, url).is_some_and(|p| p.rest.starts_with("v/") && p.rest.split('/').count() == 3)
    }

    /// 검증 경로 주소(`<복사본>/v/<토큰>/<이름>`)에서 토큰을 꺼낸다. 검증 경로가 아니면 None.
    pub(crate) fn verification_token(&self, url: &str) -> Option<String> {
        let p = frozen_url::parse(&self.base, url)?;
        let mut it = p.rest.split('/');
        match (it.next(), it.next(), it.next(), it.next()) {
            (Some("v"), Some(token), Some(_), None) if !token.is_empty() => Some(token.to_string()),
            _ => None,
        }
    }

    /// HTML 복사본 자원·문서 응답 하나. `body`에는 `Content-Type`과 CSP가 붙는다.
    fn hybrid_response(&self, mime: &str, csp: &str, body: Vec<u8>) -> Response {
        let mut headers = vec![("Content-Type".to_string(), mime.to_string()), ("Cache-Control".to_string(), "no-store".to_string())];
        headers.extend(security_headers(csp));
        Response { status: 200, headers, body }
    }

    /// `<id>/v/<토큰>/<이름>`: 검증 중인 정제본. 문서는 한 번만 내주고, 자원은 그 토큰의 것만 내준다. 토큰이 없거나 복사본 id가 다르면 404.
    /// `base`: 요청 주소의 접두사(기본 호스트 또는 확대 단계의 호스트). 문서의 CSP는 그 호스트의 경로만 연다.
    fn verify_route(&self, base: &str, id: &str, rest: &str) -> Response {
        let not_found = || resp(404, None, "no-store", Vec::new());
        let mut it = rest.splitn(3, '/');
        let (_, Some(token), Some(name)) = (it.next(), it.next(), it.next()) else { return not_found() };
        let mut map = self.verify.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, v| v.expires > now);
        let Some(v) = map.get_mut(token).filter(|v| v.copy == id) else { return not_found() };
        let prefix = format!("{base}{id}/v/{token}/");
        if name == "index" {
            if v.doc_served {
                return not_found();
            }
            v.doc_served = true;
            return self.hybrid_response("text/html; charset=utf-8", &hybrid_csp(&prefix, false, None), v.doc.clone());
        }
        match v.files.get(name) {
            Some((mime, b)) if package::valid_resource_id(name) => self.hybrid_response(mime, HYBRID_RESOURCE_CSP, b.clone()),
            _ => not_found(),
        }
    }

    /// `<id>/h/…`: 저장된 HTML 복사본(통과한 것만). 문서는 `h`·`h/`·`h/index`, 자원은 `h/<id>`. 복사본은 자기 목록에 있는 자원만 내준다.
    fn hybrid_route(&self, base: &str, id: &str, rest: &str) -> Response {
        let not_found = || resp(404, None, "no-store", Vec::new());
        let Some(m) = self.eligible(id) else { return not_found() };
        let prefix = format!("{base}{id}/h/");
        let name = rest.strip_prefix("h").unwrap_or("").trim_start_matches('/');
        if matches!(name, "" | "index") {
            return match package::document(&self.store, id, &m) {
                Some(doc) => self.hybrid_response("text/html; charset=utf-8", &hybrid_csp(&prefix, false, None), doc),
                None => {
                    self.forget(id);
                    not_found()
                }
            };
        }
        match package::resource(&self.store, id, &m, name) {
            Some((mime, b)) => self.hybrid_response(&mime, HYBRID_RESOURCE_CSP, b),
            None => {
                // 목록에 있는 자원을 읽지 못했다(없다, 열리지 않는다, 길이·해시가 어긋난다). 목록에 없는 이름은 그냥 404다
                if m.resources.iter().any(|r| r.id == name) {
                    self.forget(id);
                }
                not_found()
            }
        }
    }

    /// 이 복사본의 "통과" 판정을 거둔다: 자원을 읽다 실패했으면 다음 요청은 전체 점검을 다시 해서 깨졌으면 이미지 복사본을 낸다
    /// (이미 통과를 기억하면 목록만 보고 HTML 복사본을 계속 내서, 빠진 자원 때문에 깨진 화면이 보인다).
    fn forget(&self, id: &str) {
        self.html_verdict.lock().unwrap().remove(id);
    }

    /// 설정이 켜져 있고 이 복사본의 HTML 판이 통과했으면, 동결 화면 주소로 HTML 복사본의 문서를 직접 내준다(읽기 전용).
    /// 상대 주소가 복사본의 자원 경로로 풀리도록 `<base>`를 우리가 넣고(정제본에는 `<base>`가 없다), CSP의 `base-uri`는 같은 경로로만 연다.
    /// 읽지 못하거나 어긋나면 None이라 호출하는 쪽이 이미지 복사본을 낸다(원래 주소로 보내지 않는다).
    /// `base`: 동결 화면 주소의 접두사. 자원 경로(`<base href>`)·되살림 단추도 같은 호스트로 둔다: 확대 단계의 호스트에서 연 화면이 기본 호스트의
    /// 자원을 부르면 출처가 달라 요청 검사가 막는다.
    fn hybrid_display(&self, base: &str, id: &str) -> Option<Response> {
        if !self.display.load(Ordering::SeqCst) {
            return None;
        }
        let m = self.eligible(id)?;
        let Some(bytes) = package::document(&self.store, id, &m) else {
            self.forget(id);
            return None;
        };
        let mut doc = String::from_utf8(bytes).ok()?;
        strip_legacy_title_mark(&mut doc);
        let prefix = format!("{base}{id}/h/");
        let at = doc.find("<head>")? + "<head>".len();
        // 탭 아이콘: 이미지 복사본·자리표시 화면과 같은 흐린 사이트 아이콘(없으면 지구본)을 문서 머리에 바로 넣는다. 정제본은 사이트의 아이콘 링크를 버리므로
        // 넣지 않으면 크롬의 기본 아이콘이 보였다(같은 탭이 이미지 복사본으로 열리면 사이트 아이콘이라 둘 사이에서 아이콘이 바뀌었다)
        let icon = crate::frozen_icon::data_url(self.store.icon(id).as_deref());
        let mut shown = format!("{}<base href=\"{prefix}\"><link rel=\"icon\" href=\"{icon}\">{}", &doc[..at], &doc[at..]);
        // 이미지 복사본과 같은 "이 탭 재우지 않기" 단추(마우스를 올려야 보인다). 정제본은 `</body>`로 끝나고, 없으면 문서 끝에 붙인다(본문으로 들어간다).
        // 화면을 열면 입력 기록(`cover::copy_rec_script`)이 단추를 `<html>`의 마지막 자식으로 옮긴다: body에 transform이 있는 사이트에서도 뷰포트에 붙어 있게
        let nonce = crate::util::new_id();
        let chip = frozen_page::html_keep_chip(base, id, &nonce);
        match shown.rfind("</body>") {
            Some(i) => shown.insert_str(i, &chip),
            None => shown.push_str(&chip),
        }
        Some(self.hybrid_response("text/html; charset=utf-8", &hybrid_csp(&prefix, true, Some(&nonce)), shown.into_bytes()))
    }

    pub fn respond(&self, url: &str) -> Response {
        self.respond_from(url, None)
    }

    /// `respond`와 같되 요청을 보낸 탭(`from_tab`: 대상 id)을 알면 함께 받는다. 탭마다 달라지는 사건(`SiteEvent::Keep`)이 어느 탭의 것인지 가리는 데 쓴다.
    pub fn respond_from(&self, url: &str, from_tab: Option<&str>) -> Response {
        let Some(Parsed { id, rest, orig, lazy, title, post, note, zoom }) = frozen_url::parse(&self.base, url) else {
            return resp(404, None, "no-store", Vec::new());
        };
        // 이 화면이 열린 호스트(확대 단계의 호스트일 수 있다): 화면이 부르는 자원·단추 주소를 모두 같은 호스트로 만든다(같은 출처, 같은 배율)
        let base = frozen_url::zoom_base(&self.base, zoom);
        // HTML 복사본의 길: 검증 중인 정제본(`v/`)은 복사본이 저장소에 있는지와 상관없이 토큰으로만, 저장된 것(`h/`)은 통과한 복사본만
        if rest.starts_with("v/") {
            return self.verify_route(&base, &id, &rest);
        }
        if rest == "h" || rest.starts_with("h/") {
            return self.hybrid_route(&base, &id, &rest);
        }
        let Some(meta) = self.store.meta(&id) else {
            // 앱을 다시 켤 때 복사본 없이 되살린 탭의 자리표시 화면: 제목과 주소만 보여 주고, 눌러서 열 때 되살아난다.
            // 양식 전송(POST)의 결과 주소(`p=1`)는 복사본이 없어졌어도 같은 자리표시 화면이다: 원래 주소를 GET으로 열면 결과가 아니고, 저절로 다시 전송해서도 안 된다
            if lazy || post {
                match (rest.as_str(), &orig) {
                    ("", Some(o)) => {
                        // 복사본이 없으니 받아 둔 아이콘도 없다: 지구본 모양
                        let html = frozen_page::render_lazy(&base, &id, title.as_deref(), o, post, None);
                        return resp(200, Some("text/html; charset=utf-8"), "no-store", html.into_bytes());
                    }
                    ("revive", _) => {
                        let _ = self.events.send(SiteEvent::Revive { id });
                        return resp(204, None, "no-store", Vec::new());
                    }
                    _ => {}
                }
            }
            // 복사본이 없다(탭을 닫았다 다시 연 경우, 옛 기록 항목 등): 주소에 실린 원래 주소로 보낸다
            return match orig {
                Some(o) if rest.is_empty() => redirect(&o),
                _ => resp(404, None, "no-store", Vec::new()),
            };
        };
        match rest.as_str() {
            "" => {
                // 개발 설정: 통과한 복사본은 HTML 판으로(읽기 전용). 아니면 언제나 이미지 복사본
                if !post && !note {
                    if let Some(r) = self.hybrid_display(&base, &id) {
                        crate::trace::log(format!("site: copy {} opened as the html copy", &id[..id.len().min(6)]));
                        return r;
                    }
                }
                crate::trace::log(format!("site: copy {} opened as the image copy", &id[..id.len().min(6)]));
                let layers = self.store.layers(&id).unwrap_or_default();
                let icon = self.store.icon(&id);
                let html = frozen_page::render(&base, &meta, &layers, &frozen_page::plan(&meta), icon.as_deref(), note);
                resp(200, Some("text/html; charset=utf-8"), "no-store", html.into_bytes())
            }
            "revive" => {
                let _ = self.events.send(SiteEvent::Revive { id });
                resp(204, None, "no-store", Vec::new())
            }
            "gap" => {
                let _ = self.events.send(SiteEvent::Gap { id });
                resp(204, None, "no-store", Vec::new())
            }
            "keep" => {
                // 요청한 탭을 모르면 요청이 온 지금 그 복사본을 보는 탭이 하나뿐일 때만 그 탭이다(처리 시점이 아니라 요청 시점의 기준)
                let tab = from_tab.map(str::to_string).or_else(|| self.sole_holder.get().and_then(|f| f(&id)));
                let _ = self.events.send(SiteEvent::Keep { id, tab });
                resp(204, None, "no-store", Vec::new())
            }
            name if name.strip_prefix("pin").is_some_and(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit())) => self.image(&id, name, "image/jpeg"),
            name @ ("ov" | "pins" | "pinstrip") => self.image(&id, name, "image/jpeg"),
            t if t.starts_with('t') && t[1..].chars().all(|c| c.is_ascii_digit()) => self.image(&id, t, "image/webp"),
            _ => resp(404, None, "no-store", Vec::new()),
        }
    }

    fn image(&self, id: &str, name: &str, ct: &str) -> Response {
        match self.store.file(id, name) {
            Some(b) => resp(200, Some(ct), "private, max-age=31536000, immutable", b),
            None => resp(404, None, "no-store", Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Layers, Meta, PageText, Tile};
    use tokio::sync::mpsc::unbounded_channel;

    const B: &str = "http://tabripple.invalid/f/";

    fn setup() -> (FrozenSite, tokio::sync::mpsc::UnboundedReceiver<SiteEvent>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("trcore-site-{}", crate::util::new_id()));
        let store = Arc::new(Store::open(&dir, crate::vault::Vault::default()).unwrap());
        let meta = Meta {
            id: "c1".into(), target_id: "T".into(), url: "https://a.com/".into(), title: "t".into(), favicon: String::new(), ts: 0,
            scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800, dpr: 1.0, page_w: 1000, page_h: 500, full_h: 500,
            tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
        };
        store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9, 9])]).unwrap();
        let (tx, rx) = unbounded_channel();
        (FrozenSite::new(B, store, tx), rx, dir)
    }

    /// 통과를 기억한 뒤 목록이 열리지 않게 되면(파일이 사라졌다) 통과 기억도 거둔다: 다음 요청이 전체 점검을 다시 해서 깨진 복사본이면 이미지 복사본을 낸다.
    #[test]
    fn a_manifest_that_stops_opening_clears_the_remembered_pass() {
        use crate::hybrid::{Env, Metrics, Timings, package, sanitize::{Resource, Sanitized, Stats}};
        let dir = std::env::temp_dir().join(format!("trcore-site-{}", crate::util::new_id()));
        let store = Arc::new(Store::open(&dir, crate::vault::Vault::with_key(&[5; crate::vault::KEY_LEN])).unwrap());
        let meta = Meta {
            id: "c1".into(), target_id: "T".into(), url: "https://a.com/".into(), title: "t".into(), favicon: String::new(), ts: 0,
            scroll_x: 0, scroll_y: 0, vw: 1000, vh: 800, dpr: 1.0, page_w: 1000, page_h: 500, full_h: 500,
            tiles: vec![Tile { y: 0, h: 500, ok: true }], overlay: None, bytes: 3, fid: Default::default(), no_store: false, post: false, retired: None, hybrid: None, zoom: None,
        };
        store.save(meta, &Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9, 9])]).unwrap();
        let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
        let metrics = Metrics { ssim_view: 0.999, mae_view: 0.1, worst_patch_view: 0.99, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        let s = Sanitized { document: "<!doctype html><html><body>x</body></html>".into(), resources: vec![Resource { id: "c0".into(), mime: "text/css", bytes: b"p{}".to_vec() }], stats: Stats::default(), scrolls: vec![] };
        package::publish(&store, "c1", package::accepted(s, env, metrics, Timings::default())).unwrap();
        let (tx, _rx) = unbounded_channel();
        let site = FrozenSite::new(B, store, tx);
        assert!(site.eligible("c1").is_some());
        assert_eq!(site.html_verdict.lock().unwrap().get("c1"), Some(&true));
        std::fs::remove_file(dir.join("c1").join(package::MANIFEST_FILE)).unwrap();
        assert!(site.eligible("c1").is_none(), "the manifest is gone");
        assert!(site.html_verdict.lock().unwrap().get("c1").is_none(), "the remembered pass must be cleared so the next request re-checks everything");
        // 다시 점검하면 깨진 것으로 굳는다
        assert!(site.eligible("c1").is_none());
        assert_eq!(site.html_verdict.lock().unwrap().get("c1"), Some(&false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn serves_page_tiles_and_events() {
        let (site, mut rx, dir) = setup();
        let page = site.respond(&frozen_url::build(B, "c1", "https://a.com/"));
        assert_eq!(page.status, 200);
        assert!(String::from_utf8(page.body).unwrap().contains("c1/t0"));
        assert_eq!(site.respond(&format!("{B}c1/t0")).body, vec![9, 9, 9]);
        assert_eq!(site.respond(&format!("{B}c1/t7")).status, 404);
        assert_eq!(site.respond(&format!("{B}c1/revive")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Revive { id: "c1".into() });
        assert_eq!(site.respond(&format!("{B}c1/gap?i=2")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Gap { id: "c1".into() });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 사본 화면에는 마우스를 올려야 보이는 "이 탭 재우지 않기" 단추가 있고(스크립트 없이 링크 하나), 누르면 서버가 알아챈다(응답 204라 화면은 그대로).
    /// 평소에는 보이지 않고 눌림도 받지 않아야 한다: 사본의 모습과 아무 데나 눌러 되살리는 동작을 바꾸지 않는다. 복사본 없는 자리표시 화면에는 없다.
    #[test]
    fn the_copy_offers_a_hover_only_keep_button() {
        let (site, mut rx, dir) = setup();
        let html = String::from_utf8(site.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        assert!(html.contains(&format!("href=\"{B}c1/keep\"")) && html.contains(&format!(">{}</a>", crate::frozen_page::KEEP_CHIP)));
        assert!(html.contains(&format!("title=\"{}\"", crate::frozen_page::KEEP_CHIP_HINT)));
        assert!(html.contains("opacity:0;pointer-events:none") && html.contains("html:hover .k{opacity:.92;pointer-events:auto}"));
        assert!(!html.contains("<script"));
        assert_eq!(site.respond(&format!("{B}c1/keep")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Keep { id: "c1".into(), tab: None });
        // 요청한 탭을 아는 쪽(앱의 스킴 핸들러)은 그 탭을 함께 알린다
        assert_eq!(site.respond_from(&format!("{B}c1/keep"), Some("T9")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Keep { id: "c1".into(), tab: Some("T9".into()) });
        // 요청한 탭을 모르면 요청이 온 때의 조회로 정한다(여럿이 보고 있었으면 None). 알려 준 탭은 조회보다 앞선다
        site.set_sole_holder(|copy| (copy == "c1").then(|| "ONLY".to_string()));
        assert_eq!(site.respond(&format!("{B}c1/keep")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Keep { id: "c1".into(), tab: Some("ONLY".into()) });
        assert_eq!(site.respond_from(&format!("{B}c1/keep"), Some("T9")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Keep { id: "c1".into(), tab: Some("T9".into()) });
        // 복사본이 없는 자리표시 화면에는 단추도 주소도 없다
        let lazy = String::from_utf8(site.respond(&frozen_url::build_lazy(B, "nocopy", "https://a.com/", "t")).body).unwrap();
        assert!(!lazy.contains("/keep"));
        assert_eq!(site.respond(&format!("{B}nocopy/keep?lz=1")).status, 404);
        assert!(rx.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// HTML 복사본으로 연 동결 화면에도 같은 "이 탭 재우지 않기" 단추가 있다: 문구·설명·주소가 같고, 마우스를 올려야 보이며, 스크립트는 없다.
    /// 그 스타일은 이 응답의 CSP가 nonce로만 허용하고(정제본의 인라인 `<style>`은 여전히 막힌다), 사이트의 `.k`와 겹치지 않게 id로 건다.
    #[test]
    fn the_html_copy_offers_the_same_hover_only_keep_button() {
        use crate::hybrid::sanitize::{Resource, Sanitized, Stats};
        use crate::hybrid::{Env, Metrics, Timings, package};
        let (site, mut rx, dir) = setup();
        site.set_display(true);
        let s = Sanitized {
            document: "<!doctype html><html><head></head><body><a class=\"k\" href=\"#x\">site k</a><p id=\"x\">x</p></body></html>".into(),
            resources: vec![Resource { id: "c0".into(), mime: "text/css", bytes: b"p{color:red}".to_vec() }],
            stats: Stats::default(),
            scrolls: Vec::new(),
        };
        let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
        let m = Metrics { ssim_view: 1.0, mae_view: 0.0, worst_patch_view: 1.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        assert!(package::publish(&site.store, "c1", package::accepted(s, env, m, Timings::default())).unwrap());
        let r = site.respond(&frozen_url::build(B, "c1", "https://a.com/"));
        let html = String::from_utf8(r.body.clone()).unwrap();
        assert!(html.contains("<base href="), "the html copy is shown: {html}");
        // 탭 아이콘은 이미지 복사본과 같은 흐린 아이콘이 문서 머리에 처음부터 있다(정제본에는 아이콘 링크가 없다)
        let icon = format!("<link rel=\"icon\" href=\"{}\">", crate::frozen_icon::data_url(site.store.icon("c1").as_deref()));
        assert_eq!(html.matches("rel=\"icon\"").count(), 1, "{html}");
        assert!(html.find(&icon).is_some_and(|at| at < html.find("</head>").unwrap()), "the html copy carries the copy's tab icon in its head: {html}");
        let id = crate::frozen_page::HTML_KEEP_ID;
        let chip = format!(
            "<a id=\"{id}\" draggable=\"false\" href=\"{B}c1/keep\" title=\"{}\">{}</a></body>",
            crate::frozen_page::KEEP_CHIP_HINT,
            crate::frozen_page::KEEP_CHIP
        );
        assert!(html.contains(&chip), "the keep button sits at the end of the body: {html}");
        assert_eq!(crate::frozen_page::KEEP_CHIP, "이 탭 재우지 않기");
        assert_eq!(crate::frozen_page::KEEP_CHIP_HINT, "이 탭을 다시 불러오고, 앞으로 사본으로 바꾸지 않아요.");
        assert!(html.contains("opacity:0!important;pointer-events:none!important") && html.contains(&format!("html:hover #{id}{{opacity:.92!important;pointer-events:auto!important}}")));
        assert!(!html.contains("<script") && html.contains("<a class=\"k\" href=\"#x\">site k</a>"), "the site's own .k element is left alone");
        // 단추의 스타일만 nonce로 허용한다
        let nonce = html.split("<style nonce=\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or_default().to_string();
        assert!(nonce.len() >= 16, "{html}");
        let csp = r.header("Content-Security-Policy").unwrap_or_default().to_string();
        assert!(csp.contains(&format!("style-src {B}c1/h/ 'nonce-{nonce}'; style-src-attr 'unsafe-inline'; script-src 'none';")), "{csp}");
        // 다음 응답은 다른 nonce다
        let again = String::from_utf8(site.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        assert!(!again.contains(&format!("nonce=\"{nonce}\"")));
        // 저장된 길(`h/index`)로 직접 읽는 문서에는 단추가 없다(동결 화면으로 열 때만 얹는다)
        let raw = String::from_utf8(site.respond(&format!("{B}c1/h/index")).body).unwrap();
        assert!(!raw.contains(id) && !raw.contains("nonce"), "{raw}");
        // 누르면 이미지 복사본의 단추와 같은 사건이다
        assert_eq!(site.respond_from(&format!("{B}c1/keep"), Some("T9")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Keep { id: "c1".into(), tab: Some("T9".into()) });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 표지를 붙이던 때 저장된 HTML 복사본(`<title>⏸ …`)도 동결 화면으로 열 때는 표지 없이 나간다. 본문의 같은 글자는 건드리지 않는다.
    #[test]
    fn a_legacy_marked_html_copy_is_shown_without_the_mark() {
        use crate::hybrid::sanitize::{Sanitized, Stats};
        use crate::hybrid::{Env, Metrics, Timings, package};
        let (site, _rx, dir) = setup();
        site.set_display(true);
        let mark = crate::frozen_mark::MARK;
        let s = Sanitized {
            document: format!("<!doctype html><html><head><title>{mark} 옛 제목</title></head><body><p>{mark} 본문</p></body></html>"),
            resources: Vec::new(),
            stats: Stats::default(),
            scrolls: Vec::new(),
        };
        let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
        let m = Metrics { ssim_view: 1.0, mae_view: 0.0, worst_patch_view: 1.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        assert!(package::publish(&site.store, "c1", package::accepted(s, env, m, Timings::default())).unwrap());
        let html = String::from_utf8(site.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        assert!(html.contains("<base href=") && html.contains("<title>옛 제목</title>"), "{html}");
        assert!(html.contains(&format!("<p>{mark} 본문</p>")), "{html}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lazy_placeholder_has_no_script_and_revives_on_click() {
        let (site, mut rx, dir) = setup();
        let r = site.respond(&frozen_url::build_lazy(B, "nocopy", "https://a.com/x?y=1&z=2", "제목 <1>"));
        assert_eq!(r.status, 200);
        let html = String::from_utf8(r.body).unwrap();
        // 탭 줄 제목에도 표지가 없고, 화면 안의 제목과 같다
        assert!(html.contains("<title>제목 &lt;1&gt;</title>") && html.contains("<b>제목 &lt;1&gt;</b>") && !html.contains(crate::frozen_mark::MARK));
        assert!(html.contains("https://a.com/x?y=1&amp;z=2"));
        assert!(html.contains("<link rel=\"icon\" href=\"data:image/svg+xml;base64,"));
        assert!(html.contains(&format!("href=\"{B}nocopy/revive?lz=1\"")) && !html.contains("<script"));
        assert_eq!(site.respond(&format!("{B}nocopy/revive?lz=1")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Revive { id: "nocopy".into() });
        // lz 표지가 없으면 복사본 없는 revive는 그대로 404
        assert_eq!(site.respond(&format!("{B}nocopy/revive")).status, 404);
        assert!(rx.try_recv().is_err());
        assert!(!html.contains(crate::frozen_page::POST_NOTE));
        // POST 결과였던 탭의 자리표시 화면은 누르면 무엇이 일어나는지 알린다(그래도 스크립트는 없다)
        let held = String::from_utf8(site.respond(&frozen_url::build_lazy_post(B, "held", "https://a.com/pay", "결제 완료")).body).unwrap();
        assert!(held.contains(crate::frozen_page::POST_NOTE) && held.contains("held/revive?lz=1") && !held.contains("<script"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 모든 응답(화면, 타일, 204, 404, 리다이렉트)이 프레임 금지·Referer 없음·스크립트 없음 머리글을 갖는다.
    #[test]
    fn every_response_carries_the_security_headers() {
        let (site, _rx, dir) = setup();
        let urls = [
            frozen_url::build(B, "c1", "https://a.com/"),
            format!("{B}c1/t0"),
            format!("{B}c1/revive"),
            format!("{B}c1/t7"),
            frozen_url::build(B, "gone", "https://a.com/"),
            frozen_url::build_lazy(B, "p", "https://a.com/", "t"),
        ];
        for u in &urls {
            let r = site.respond(u);
            assert_eq!(r.header("X-Frame-Options"), Some("DENY"), "{u}");
            assert_eq!(r.header("Referrer-Policy"), Some("no-referrer"), "{u}");
            assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"), "{u}");
            assert_eq!(r.header("Cross-Origin-Resource-Policy"), Some("same-origin"), "{u}");
            let csp = r.header("Content-Security-Policy").unwrap_or_default();
            assert!(csp.starts_with("default-src 'none'"), "{u}: {csp}");
            assert!(csp.contains("frame-ancestors 'none'") && csp.contains("base-uri 'none'") && csp.contains("form-action 'none'"), "{u}: {csp}");
            assert!(!csp.contains("script-src") && !csp.contains("unsafe-eval") && !csp.contains("connect-src"), "{u}: {csp}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn set_header_replaces_case_insensitively() {
        let mut r = resp(200, Some("text/html"), "no-store", Vec::new());
        r.set_header("content-security-policy", ARCHIVE_CSP);
        assert_eq!(r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy")).count(), 1);
        assert_eq!(r.header("Content-Security-Policy"), Some(ARCHIVE_CSP));
    }

    /// 양식 전송(POST) 결과의 복사본 주소는 복사본이 없어져도 원래 주소를 GET으로 열지 않고 눌러야 여는 자리표시 화면을 보인다.
    #[test]
    fn a_missing_form_result_copy_shows_the_held_placeholder_not_a_get_of_the_original() {
        let (site, mut rx, dir) = setup();
        let r = site.respond(&frozen_url::build_post(B, "gone", "https://a.com/pay", "결제 완료"));
        assert_eq!(r.status, 200, "no redirect to the original address");
        assert!(r.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("Location")));
        let html = String::from_utf8(r.body).unwrap();
        assert!(html.contains(crate::frozen_page::POST_NOTE) && html.contains("gone/revive?lz=1") && html.contains("결제 완료") && !html.contains("<script"));
        // 누르면 되살리는 이벤트가 간다
        assert_eq!(site.respond(&format!("{B}gone/revive?lz=1")).status, 204);
        assert_eq!(rx.try_recv().unwrap(), SiteEvent::Revive { id: "gone".into() });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 저장한 HTML 복사본의 자원 하나가 깨지거나 사라졌으면 문서만 멀쩡해도 HTML 복사본은 쓰지 않고(이미지 복사본을 낸다) 색인도 통과가 아니게 바뀐다.
    #[test]
    fn a_damaged_subresource_makes_the_site_serve_the_image_copy_instead_of_the_html_copy() {
        use crate::hybrid::sanitize::{Resource, Sanitized, Stats};
        use crate::hybrid::{Env, Metrics, Timings, package};
        let (site, _rx, dir) = setup();
        site.set_display(true);
        // 같은 판 둘(c1, c2): 문서에 `<head>`가 있어야 직접 내주는 길도 열린다
        let mut meta2 = site.store.meta("c1").unwrap();
        meta2.id = "c2".into();
        site.store.save(meta2, &crate::store::Layers::default(), &PageText::default(), &[("t0".into(), vec![9, 9, 9])]).unwrap();
        for id in ["c1", "c2"] {
            let s = Sanitized {
                document: "<!doctype html><html><head></head><body><img src=\"r0\"></body></html>".into(),
                resources: vec![Resource { id: "r0".into(), mime: "image/png", bytes: b"\x89PNG\r\n\x1a\n0123".to_vec() }, Resource { id: "c0".into(), mime: "text/css", bytes: b"p{color:red}".to_vec() }],
                stats: Stats::default(),
                scrolls: Vec::new(),
            };
            let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
            let m = Metrics { ssim_view: 1.0, mae_view: 0.0, worst_patch_view: 1.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
            assert!(package::publish(&site.store, id, package::accepted(s, env, m, Timings::default())).unwrap());
        }
        let page = |id: &str| site.respond(&frozen_url::build(B, id, "https://a.com/"));
        let doc = |id: &str| site.respond(&format!("{B}{id}/h/index"));
        // 멀쩡하면 HTML 복사본이 나간다(직접 내주는 길과 저장된 길 모두)
        assert!(String::from_utf8(page("c1").body).unwrap().contains("<base href="), "html copy is shown");
        assert_eq!(doc("c1").status, 200);
        assert_eq!(site.respond(&format!("{B}c1/h/c0")).status, 200);
        // c2의 CSS 자원(문서가 아니다)이 깨졌다
        let p = dir.join("c2").join("h_c0");
        let mut b = std::fs::read(&p).unwrap();
        let last = b.len() - 1;
        b[last] ^= 1;
        std::fs::write(&p, b).unwrap();
        let shown = String::from_utf8(page("c2").body).unwrap();
        assert!(shown.contains("c2/t0") && !shown.contains("<base href="), "the image copy is served: {shown}");
        assert_eq!(doc("c2").status, 404, "the html document route is closed too");
        assert_eq!(site.respond(&format!("{B}c2/h/r0")).status, 404, "even the intact resources are not served");
        let h = site.store.meta("c2").unwrap().hybrid.unwrap();
        assert!(!h.accepted && h.reason.as_deref() == Some("package_corrupt"), "{h:?}");
        // 자원 파일이 사라진 경우도 같다(c1: 이미 통과로 점검을 마친 복사본은 점검을 다시 하지 않지만, 새 프로세스라면 걸러진다)
        std::fs::remove_file(dir.join("c1").join("h_r0")).unwrap();
        let fresh = FrozenSite::new(B, site.store.clone(), unbounded_channel().0);
        fresh.set_display(true);
        let shown = String::from_utf8(fresh.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        assert!(shown.contains("c1/t0") && !shown.contains("<base href="), "a missing resource also means the image copy: {shown}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 통과를 기억한 복사본이라도 자원 하나를 읽지 못하면(나중에 없어졌거나 깨졌다) 그 판정을 거두어, 다음 페이지 열기는 이미지 복사본을 낸다. 목록에 없는 이름의 404는 판정을 건드리지 않는다.
    #[test]
    fn a_resource_that_fails_to_read_later_drops_the_cached_good_verdict() {
        use crate::hybrid::sanitize::{Resource, Sanitized, Stats};
        use crate::hybrid::{Env, Metrics, Timings, package};
        let (site, _rx, dir) = setup();
        site.set_display(true);
        let s = Sanitized {
            document: "<!doctype html><html><head></head><body><img src=\"r0\"></body></html>".into(),
            resources: vec![Resource { id: "r0".into(), mime: "image/png", bytes: b"\x89PNG\r\n\x1a\n0123".to_vec() }],
            stats: Stats::default(),
            scrolls: Vec::new(),
        };
        let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
        let m = Metrics { ssim_view: 1.0, mae_view: 0.0, worst_patch_view: 1.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        assert!(package::publish(&site.store, "c1", package::accepted(s, env, m, Timings::default())).unwrap());
        let page = || String::from_utf8(site.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        assert!(page().contains("<base href="), "the full check passed and the verdict is cached");
        assert_eq!(site.respond(&format!("{B}c1/h/r0")).status, 200);
        // 목록에 없는 이름은 그냥 404다
        assert_eq!(site.respond(&format!("{B}c1/h/r9")).status, 404);
        assert!(page().contains("<base href="), "an unknown name does not drop the verdict");
        // 자원 파일이 나중에 사라졌다: 그 요청은 404이고 판정을 거둔다
        std::fs::remove_file(dir.join("c1").join("h_r0")).unwrap();
        assert!(page().contains("<base href="), "until something reads the missing file the cached verdict still holds");
        assert_eq!(site.respond(&format!("{B}c1/h/r0")).status, 404);
        let shown = page();
        assert!(shown.contains("c1/t0") && !shown.contains("<base href="), "the next page load serves the image copy: {shown}");
        assert!(site.store.meta("c1").unwrap().hybrid.is_some_and(|h| !h.accepted));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 파일 시스템이 잠깐 읽기를 거부하면 그 요청은 이미지 복사본이지만, 복사본을 깨진 것으로 적거나 나쁜 판정을 굳히지 않는다: 읽을 수 있게 되면 HTML 복사본이 다시 나간다.
    #[test]
    fn a_transient_read_error_serves_the_image_copy_without_a_permanent_verdict() {
        use crate::hybrid::sanitize::{Resource, Sanitized, Stats};
        use crate::hybrid::{Env, Metrics, Timings, package};
        use std::os::unix::fs::PermissionsExt;
        let (site, _rx, dir) = setup();
        site.set_display(true);
        let s = Sanitized {
            document: "<!doctype html><html><head></head><body><img src=\"r0\"></body></html>".into(),
            resources: vec![Resource { id: "r0".into(), mime: "image/png", bytes: b"\x89PNG\r\n\x1a\n0123".to_vec() }],
            stats: Stats::default(),
            scrolls: Vec::new(),
        };
        let env = Env { vw: 1000, vh: 800, dpr: 1.0, zoom: 1.0, page_zoom: 1.0, dark: false, scroll_x: 0, scroll_y: 0 };
        let m = Metrics { ssim_view: 1.0, mae_view: 0.0, worst_patch_view: 1.0, bad_patches_view: 0.0, full: None, excluded_view: 0.0 };
        assert!(package::publish(&site.store, "c1", package::accepted(s, env, m, Timings::default())).unwrap());
        let page = || String::from_utf8(site.respond(&frozen_url::build(B, "c1", "https://a.com/")).body).unwrap();
        let p = dir.join("c1").join("h_r0");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let shown = page();
        assert!(shown.contains("c1/t0") && !shown.contains("<base href="), "the image copy while the file cannot be read: {shown}");
        let h = site.store.meta("c1").unwrap().hybrid.unwrap();
        assert!(h.accepted && h.reason.is_none(), "not marked corrupt: {h:?}");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(page().contains("<base href="), "no permanent bad verdict: the html copy is back once the file reads");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_copy_redirects_to_the_original_url() {
        let (site, mut rx, dir) = setup();
        let r = site.respond(&frozen_url::build(B, "gone", "https://a.com/x?y=1"));
        assert_eq!(r.status, 302);
        assert!(r.headers.contains(&("Location".to_string(), "https://a.com/x?y=1".to_string())));
        assert_eq!(site.respond(&format!("{B}gone/revive")).status, 404);
        assert!(rx.try_recv().is_err());
        assert_eq!(site.respond(&format!("{B}gone")).status, 404);
        let _ = std::fs::remove_dir_all(dir);
    }
}
