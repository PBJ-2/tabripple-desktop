//! 읽기 한 번: 세션(`tabripple-read-session`)이 주소를 가져와 문서를 만들고 스크립트를 돌린 뒤, 글·링크·스냅샷을 헬퍼 프로토콜의 JSON 결과로 옮긴다.
//! 세션은 요청마다 새로 만들고 끝나면 버린다(디스크에는 아무것도 남기지 않는다).
//! 사용자 쿠키는 이 프로세스에 오지 않는다: 부모의 가져오기 중개자가 요청에 붙이고, 응답의 쿠키 심기도 중개자가 받는다.
//! 세션의 쿠키 항아리에는 페이지 스크립트가 `document.cookie`로 만든 쿠키만 생긴다.
use serde_json::{json, Value};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tabripple_read_session::{read as read_session, startup_snapshot_fingerprint, ExtractOptions, FetchPort, Limit, ReadConfig, ReadError, ReadJob, StartupSnapshot};
use url::Url;

use crate::protocol::{ErrBody, ErrKind, ReadParams, MAX_CONTENT_CHARS, MAX_LINKS_PER_RESPONSE, MAX_RESPONSE_BYTES, MAX_SETTLE_MS, MAX_TIMEOUT_MS, MAX_TITLE_CHARS, MAX_URL_BYTES};

/// 빌드 스크립트(`build.rs`)가 만들어 실행 파일에 담은 V8 시작 스냅샷(DESIGN 3.5). 읽기마다 JS 소스를 평가하는 대신 이것으로 시작한다.
/// 파일을 읽지 않고 바이트가 이미 실행 파일 안에 있으므로 샌드박스 권한을 더하지 않는다.
pub fn startup_snapshot() -> StartupSnapshot {
    StartupSnapshot {
        fingerprint: include_str!(concat!(env!("OUT_DIR"), "/tl.snap.fingerprint")),
        data: include_bytes!(concat!(env!("OUT_DIR"), "/tl.snap")),
    }
}

/// 실행 파일에 담긴 스냅샷을 이 프로세스에서 쓸 수 있는가(V8 판·기계·JS 소스가 만든 때와 같은가).
pub fn snapshot_usable() -> bool {
    startup_snapshot().fingerprint == startup_snapshot_fingerprint()
}

/// `--no-snapshot`: 스냅샷을 쓰지 않고 JS 소스를 평가해 시작한다(스냅샷의 효과를 같은 실행 파일로 견주려는 개발용 진단).
pub static USE_SNAPSHOT: AtomicBool = AtomicBool::new(true);
/// `--debug`: 결과에 `debug` 진단 칸을 붙인다(개발 진단. 에이전트는 넘기지 않는다).
pub static DEBUG: AtomicBool = AtomicBool::new(false);
/// `--eval JS`: 읽기가 끝난 문서에서 계산해 `debug_eval`에 담을 식(`--debug`와 함께 쓰는 진단).
pub static DEBUG_EVAL: OnceLock<String> = OnceLock::new();
/// `--eval2 JS`와 `--wait-ms N`: 첫 식 뒤에 이벤트 루프를 N ms 더 돌리고 계산하는 두 번째 식(약속·타이머가 끝난 결과를 보려는 진단).
pub static DEBUG_EVAL2: OnceLock<String> = OnceLock::new();
pub static DEBUG_WAIT_MS: AtomicU64 = AtomicU64::new(3000);

fn err(kind: ErrKind, message: impl Into<String>) -> ErrBody {
    ErrBody { kind, message: message.into() }
}

/// 요청 주소 검사: http·https만, 호스트 필수. (에이전트의 `urlcheck`가 먼저 걸러 주지만 헬퍼도 혼자서 막는다.)
pub fn check_url(raw: &str) -> Result<Url, ErrBody> {
    if raw.len() > MAX_URL_BYTES {
        return Err(err(ErrKind::Invalid, "url is too long"));
    }
    let u = Url::parse(raw.trim()).map_err(|_| err(ErrKind::Invalid, "not an absolute url"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(err(ErrKind::Policy, format!("{}: urls are not readable by the light engine (http and https only)", u.scheme())));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(err(ErrKind::Invalid, "url has no host"));
    }
    Ok(u)
}

/// 앞에서 `max`글자(Unicode scalar)까지만 남긴다. 잘랐으면 true.
pub fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    let cut = s.char_indices().map(|(i, _)| i).nth(max);
    (cut.map_or(s, |i| &s[..i]).to_string(), cut.is_some())
}

/// 읽기 오류를 헬퍼 프로토콜의 오류 종류로 옮긴다.
pub fn map_error(e: ReadError) -> ErrBody {
    match e {
        ReadError::Navigation(m) => err(ErrKind::Network, m),
        ReadError::Channel(m) => err(ErrKind::Network, format!("the fetch broker channel failed: {m}")),
        ReadError::NotReadable { content_type } => err(ErrKind::Invalid, format!("not a readable page: content type {content_type}")),
        ReadError::Halted(Limit::Wall) => err(ErrKind::Timeout, "time limit exceeded"),
        ReadError::Halted(Limit::Heap | Limit::Memory) => err(ErrKind::Memory, "memory limit exceeded"),
        ReadError::Halted(l) => err(ErrKind::Network, format!("the page was stopped at a resource limit ({l:?})")),
        ReadError::Parse(m) => err(ErrKind::Network, m),
        e @ ReadError::TooManyNavigations(_) => err(ErrKind::Network, e.to_string()),
        ReadError::Setup(m) => err(ErrKind::Internal, m),
    }
}

/// `read` 요청 하나를 처리한다. `port`는 부모의 가져오기 중개자 통로(없으면 모든 요청이 실패하는 통로)다.
pub async fn read(p: ReadParams, peak_mb: impl Fn() -> f64, port: Rc<dyn FetchPort>) -> Result<Value, ErrBody> {
    let started = Instant::now();
    let url = check_url(&p.url)?;
    let timeout_ms = p.timeout_ms.clamp(1_000, MAX_TIMEOUT_MS);
    let settle_ms = p.settle_ms.min(MAX_SETTLE_MS);
    let job = ReadJob { url: url.clone(), timeout: Duration::from_millis(timeout_ms), settle: Duration::from_millis(settle_ms) };
    let mut cfg = ReadConfig::default();
    if USE_SNAPSHOT.load(Ordering::Relaxed) {
        cfg.session.snapshot = Some(startup_snapshot());
    }
    let mut out = read_session(job, port, cfg).await.map_err(map_error)?;

    let snapshot_max = p.snapshot_max_chars.min(MAX_CONTENT_CHARS);
    let ex = out.extract(&ExtractOptions { max_chars: p.max_chars.min(MAX_CONTENT_CHARS), snapshot: p.snapshot, snapshot_max_bytes: snapshot_max });
    // 페이지가 정하는 메타데이터는 크기를 제한한다(본문은 max_chars가 제한한다)
    let title = truncate_chars(ex.title.trim(), MAX_TITLE_CHARS).0;
    let text_chars = ex.text.text.chars().count();
    let truncated = ex.text.total_chars > text_chars;
    let filter = p.link_filter.as_deref().map(str::trim).filter(|f| !f.is_empty()).map(str::to_lowercase);
    let matching: Vec<_> = ex.links.links.iter().filter(|l| filter.as_ref().is_none_or(|f| l.text.to_lowercase().contains(f) || l.href.to_lowercase().contains(f))).collect();
    let links: Vec<Value> = matching.iter().skip(p.link_offset).take(p.link_limit.min(MAX_LINKS_PER_RESPONSE)).map(|l| json!({ "text": l.text, "href": l.href })).collect();
    let final_url = out.url.to_string();
    let mut result = json!({
        "engine": "light",
        "url": url.as_str(),
        "final_url": Some(final_url).filter(|u| u.len() <= MAX_URL_BYTES),
        "status": Some(out.status).filter(|s| *s != 0),
        "title": title,
        "content_type": out.content_type,
        "text": ex.text.text,
        "total_chars": ex.text.total_chars,
        "truncated": truncated,
        // 본문 영역(`<main>`·`role=main`)이 시작하는 글자 자리(`total_chars`와 같은 셈). 없으면 null
        "main_offset": ex.text.main_offset,
        "links": links,
        // 거르면 맞는 링크 수, 아니면 모든 링크 수. `links_unfiltered_total`은 늘 모든 링크 수다(수집 상한 `LinkLimits::max_links`에서 멈춘다)
        "links_total": if filter.is_some() { matching.len() } else { ex.links.total },
        "links_unfiltered_total": ex.links.total,
        "links_filtered": filter.is_some(),
        "link_offset": p.link_offset,
        "hints": { "scripts": ex.hints.scripts, "noscript": ex.hints.noscript },
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "peak_footprint_mb": (peak_mb() * 10.0).round() / 10.0,
    });
    if let Some(snap) = ex.snapshot {
        result["snapshot"] = json!(snap.text);
        result["snapshot_truncated"] = json!(snap.truncated);
    }
    if DEBUG.load(Ordering::Relaxed) {
        // 개발 진단(`--debug`): 페이지 스크립트 오류와 console, 완료 사유. 계약 필드가 아니라 `debug` 하나에만 담는다.
        // `--eval JS`가 있으면 읽기가 끝난 문서에서 그 식을 계산한 결과(문자열)도 담는다.
        let cut = |s: &str| s.chars().take(400).collect::<String>();
        let mut eval = DEBUG_EVAL.get().map(|src| match out.session_mut().eval("debug-eval.js", src) {
            Ok(v) => v.chars().take(20_000).collect::<String>(),
            Err(e) => format!("eval failed: {e:?}"),
        });
        // `--eval2 JS`: 첫 식이 건 약속·타이머를 `--wait-ms`(기본 3000) 동안 더 돌린 뒤 계산하는 두 번째 식
        if let (Some(first), Some(src)) = (eval.as_mut(), DEBUG_EVAL2.get()) {
            let wait = DEBUG_WAIT_MS.load(Ordering::Relaxed);
            let _ = out.session_mut().run_loop(Duration::from_millis(wait)).await;
            match out.session_mut().eval("debug-eval2.js", src) {
                Ok(v) => first.push_str(&format!("\n--after {wait}ms--\n{}", v.chars().take(20_000).collect::<String>())),
                Err(e) => first.push_str(&format!("\n--eval2 failed: {e:?}")),
            }
        }
        result["debug_eval"] = json!(eval);
        result["debug"] = json!({
            "completion": format!("{:?}", out.completion),
            "started_from_snapshot": out.session().from_snapshot(),
            "script_errors": out.script_errors().iter().take(60).map(|e| cut(&format!("{} || {}", e.message, e.stack.lines().take(3).collect::<Vec<_>>().join(" / ")))).collect::<Vec<_>>(),
            "console": out.console().iter().take(60).map(|c| format!("{}: {}", c.level, cut(&c.text))).collect::<Vec<_>>(),
        });
    }
    fit_budget(&mut result, MAX_RESPONSE_BYTES);
    Ok(result)
}

fn cut_string_in_half(v: &mut Value) -> bool {
    let Some(s) = v.as_str() else { return false };
    let n = s.chars().count();
    if n == 0 {
        return false;
    }
    *v = json!(s.chars().take(n / 2).collect::<String>());
    true
}

/// 응답이 `budget` 바이트를 넘으면 가장 큰 칸(링크 목록, 스냅샷, 본문)부터 반씩 줄여 맞춘다. 줄이면 `truncated` 표시를 켠다.
/// 글자 수 한도만으로는 이스케이프(제어 문자 하나가 6바이트)와 UTF-8 때문에 바이트 상한을 보장할 수 없어 마지막에 바이트로 지킨다.
pub fn fit_budget(result: &mut Value, budget: usize) {
    for _ in 0..64 {
        if result.to_string().len() <= budget {
            return;
        }
        let size = |v: &Value| v.to_string().len();
        let links = size(&result["links"]);
        let snapshot = size(&result["snapshot"]);
        let text = size(&result["text"]);
        if links >= snapshot && links >= text && links > 2 {
            if let Some(a) = result["links"].as_array_mut() {
                a.truncate(a.len() / 2);
            }
        } else if snapshot >= text && result.get("snapshot").is_some_and(|v| v.is_string()) {
            cut_string_in_half(&mut result["snapshot"]);
            result["snapshot_truncated"] = json!(true);
        } else if cut_string_in_half(&mut result["text"]) {
            result["truncated"] = json!(true);
        } else {
            break;
        }
    }
    // 어떻게 해도 맞지 않으면 남은 큰 칸을 비운다(자잘한 칸은 위에서 이미 한도가 있다)
    for key in ["links", "snapshot", "text"] {
        if result.to_string().len() <= budget {
            return;
        }
        if result.get(key).is_some() {
            result[key] = if key == "links" { json!([]) } else { json!("") };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_urls_are_readable() {
        assert!(check_url("https://a.com/x").is_ok());
        for bad in ["file:///etc/passwd", "javascript:1", "data:text/html,x", "about:blank", "ftp://a.com", "not a url", "https://"] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn oversized_responses_are_cut_down_to_the_byte_budget() {
        // 제어 문자는 JSON에서 6바이트가 되므로 글자 수 한도만으로는 바이트 상한이 지켜지지 않는다
        let ctrl: String = std::iter::repeat('\u{1}').take(400_000).collect();
        let mut r = json!({
            "title": "t", "text": ctrl.clone(), "snapshot": ctrl.clone(), "truncated": false, "snapshot_truncated": false,
            "links": (0..150).map(|i| json!({ "text": ctrl[..200].to_string(), "href": format!("https://a.test/{i}") })).collect::<Vec<_>>(),
        });
        assert!(r.to_string().len() > 3 * 1024 * 1024);
        fit_budget(&mut r, 3 * 1024 * 1024);
        assert!(r.to_string().len() <= 3 * 1024 * 1024, "{}", r.to_string().len());
        assert_eq!(r["truncated"], true);
        assert!(!r["text"].as_str().unwrap().is_empty(), "the body is cut, not dropped");
        // 이미 작으면 건드리지 않는다
        let mut small = json!({ "text": "abc", "links": [], "truncated": false });
        fit_budget(&mut small, 3 * 1024 * 1024);
        assert_eq!(small["text"], "abc");
        assert_eq!(small["truncated"], false);
    }

    #[test]
    fn a_huge_url_is_refused() {
        let long = format!("https://a.test/{}", "x".repeat(10_000));
        assert!(check_url(&long).is_err());
    }

    #[test]
    fn titles_are_cut_on_character_boundaries() {
        // 여러 바이트 글자(한글 3바이트, 그림 문자 4바이트) 가운데를 자르지 않는다
        let title = "제목🙂 title";
        let (kept, cut) = truncate_chars(title, 3);
        assert!(cut);
        assert_eq!(kept, "제목🙂");
        // 한도와 길이가 같거나 한도가 더 크면 그대로다
        let n = title.chars().count();
        assert_eq!(truncate_chars(title, n).1, false);
        assert_eq!(truncate_chars(title, n + 10).0, title);
        // 한도 0이면 빈 글이고, 빈 글은 자른 것이 아니다
        assert_eq!(truncate_chars(title, 0), (String::new(), true));
        assert_eq!(truncate_chars("", 0), (String::new(), false));
    }
}
