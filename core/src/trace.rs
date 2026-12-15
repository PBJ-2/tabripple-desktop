//! 진단 로그. 파일이 정해졌을 때만(`set_file`) 한 줄씩 덧붙이고, 정하지 않으면 아무것도 하지 않는다.
//!
//! 로그에는 사용자가 본 주소가 남지 않는다: 메시지 안의 주소(`https://…`, `tabripple://frozen/…?u=…`, `data:…` 등)는 `<url>`로 바꿔 쓴다.
//! 제목·페이지 글자는 처음부터 로그에 넣지 않는다. 시험에서 주소까지 봐야 하면 `set_verbose(true)`로 켠다
//! (앱은 시험 번들에서만 `TABRIPPLE_LOG_VERBOSE=1`을 읽어 켠다. 코어는 환경 변수를 읽지 않아, 그 이름이 배포용 실행 파일에 남지 않는다).
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);

/// 시험 전용: 켜면 주소를 가리지 않는다(디버깅용).
pub fn set_verbose(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

/// 로그 파일을 정한다(처음 한 번만 먹는다). 소유자만 읽는 파일(0600)로 연다. 열지 못하면 로그 없이 계속한다.
pub fn set_file(path: &Path) {
    if let Ok(f) = OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
        let _ = FILE.set(Mutex::new(f));
    }
}

/// 켜져 있을 때만 `ms 단위 시각 메시지` 한 줄을 쓴다. 주소는 가린다(`scrub`).
pub fn log(msg: impl AsRef<str>) {
    let Some(file) = FILE.get() else { return };
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let msg = msg.as_ref();
    let line = if VERBOSE.load(Ordering::Relaxed) { msg.to_string() } else { scrub(msg) };
    if let Ok(mut f) = file.lock() {
        let _ = writeln!(f, "{ms} {line}");
    }
}

/// `://`가 없어도 주소로 보는 앞머리.
const BARE_SCHEMES: [&str; 5] = ["data:", "javascript:", "blob:", "mailto:", "about:"];

/// 글 안의 주소를 `<url>`로 바꾼다. 공백으로 나뉜 토막 안에서 주소가 시작하는 곳부터 토막 끝까지 가린다(따옴표·괄호로 감싼 주소도 가려진다).
/// 표준 오류에 사용자 데이터가 섞일 수 있는 메시지를 쓸 때도 이것을 거친다.
pub fn scrub(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while !rest.is_empty() {
        let ws = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
        out.push_str(&rest[..ws]);
        rest = &rest[ws..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        match url_start(token) {
            Some(i) => {
                out.push_str(&token[..i]);
                out.push_str("<url>");
            }
            None => out.push_str(token),
        }
        rest = &rest[end..];
    }
    out
}

/// 토막 안에서 주소가 시작하는 자리.
fn url_start(token: &str) -> Option<usize> {
    let with_slashes = token.find("://").map(|sep| {
        let head = &token[..sep];
        head.rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))).map_or(0, |i| i + 1)
    });
    let lower = token.to_ascii_lowercase();
    let bare = BARE_SCHEMES.iter().filter_map(|s| lower.find(s).filter(|i| lower.len() > i + s.len() && (*i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric()))).min();
    with_slashes.into_iter().chain(bare).min()
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn urls_are_scrubbed_from_log_lines() {
        assert_eq!(scrub("archived T1: https://bank.example/acct?id=7"), "archived T1: <url>");
        assert_eq!(scrub("revive T2: https://a.com/x at Some((0, 5))"), "revive T2: <url> at Some((0, 5))");
        assert_eq!(scrub("scheme request: tabripple://frozen/abc?u=https%3A%2F%2Fa.com"), "scheme request: <url>");
        assert_eq!(scrub("failed: Failed(\"nav to \\\"http://x.test/p\\\"\")"), "failed: Failed(\"nav to \\\"<url>");
        assert_eq!(scrub("open data:text/html,<b>secret</b> and javascript:alert(1)"), "open <url> and <url>");
        assert_eq!(scrub("blob:https://a.com/uuid"), "<url>");
        // 주소가 없는 줄은 그대로다
        let plain = "freeze T3: Frozen { copy: \"abc\", bytes: 10 }  data dir /x/y metadata: 1";
        assert_eq!(scrub(plain), plain);
        assert_eq!(scrub("about: nothing"), "about: nothing");
    }
}
