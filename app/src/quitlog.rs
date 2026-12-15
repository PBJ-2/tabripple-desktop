//! 끝내기 흔적: `<프로필>/tabripple/quit.log`에 최근 끝내기 몇 번의 단계를 짧게 남긴다.
//!
//! 왜: Cmd+Q를 눌렀는데 앱이 끝나지 않는 일이 세 번 있었고, 제품 빌드에는 진단 로그가 없어(`trace::set_file`은 시험 번들에서만 켜진다) 어느 단계에서 멈췄는지 알 수 없었다.
//! 이 파일은 단계 이름, 개수, 탭 번호, 걸린 시간만 적는다. 주소·제목·페이지 글자는 적지 않는다(적는 글은 모두 이 앱의 코드가 만든 고정된 문장이다).
//! 끝내기 시도마다 `=== quit <유닉스 초> <길>` 머리글로 시작하는 한 토막이고, 새 시도를 시작할 때 오래된 토막을 지워 `KEEP`개만 남긴다. 한 토막은 `MAX_LINES`줄까지만 쓴다.
//! 파일은 소유자만 읽는다(0600). 쓰지 못해도 끝내기는 그대로 이어진다.
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 남겨 두는 끝내기 시도 수(지금 시작하는 것 포함).
const KEEP: usize = 5;
/// 한 시도에 쓰는 줄 수 상한(머리글 제외). 넘으면 마지막에 한 줄만 남기고 더 쓰지 않는다.
const MAX_LINES: usize = 60;
const HEADER: &str = "=== quit";

static PATH: OnceLock<PathBuf> = OnceLock::new();

struct Current {
    started: Instant,
    lines: usize,
}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);

/// 파일 자리를 정한다(앱이 켜질 때 한 번). `dir`은 `<프로필>/tabripple`.
pub fn init(dir: &Path) {
    let _ = PATH.set(dir.join("quit.log"));
}

/// 새 끝내기 시도를 시작한다: 오래된 토막을 지우고 머리글을 쓴다. `via`는 어떤 길로 왔는지(고정된 글).
pub fn begin(via: &str) {
    let Some(path) = PATH.get() else { return };
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut text = keep_last(&old, KEEP - 1);
    text.push_str(&format!("{HEADER} {secs} {via}\n"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let written = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(path).and_then(|mut f| f.write_all(text.as_bytes()));
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = written.ok().map(|_| Current { started: Instant::now(), lines: 0 });
}

/// 지금 시도에 한 줄 덧붙인다(`+걸린 밀리초 글`). 시도가 시작되지 않았거나 상한을 넘었으면 아무것도 하지 않는다.
pub fn line(msg: &str) {
    let Some(path) = PATH.get() else { return };
    let mut g = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cur) = g.as_mut() else { return };
    if cur.lines > MAX_LINES {
        return;
    }
    let text = if cur.lines == MAX_LINES { "(more lines omitted)".to_string() } else { msg.to_string() };
    cur.lines += 1;
    let ms = cur.started.elapsed().as_millis();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
        let _ = writeln!(f, "+{ms}ms {text}");
    }
}

/// 마지막 `keep`개 토막만 남긴 글(토막은 `=== quit` 머리글로 시작한다). 머리글 앞의 떠돌이 줄은 버린다.
fn keep_last(content: &str, keep: usize) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for l in content.lines() {
        if l.starts_with(HEADER) {
            blocks.push(String::new());
        }
        if let Some(b) = blocks.last_mut() {
            b.push_str(l);
            b.push('\n');
        }
    }
    let skip = blocks.len().saturating_sub(keep);
    blocks.into_iter().skip(skip).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_blocks_are_kept() {
        let log = "stray\n=== quit 1 a\n+1ms x\n=== quit 2 b\n+2ms y\n=== quit 3 c\n+3ms z\n";
        assert_eq!(keep_last(log, 2), "=== quit 2 b\n+2ms y\n=== quit 3 c\n+3ms z\n");
        assert_eq!(keep_last(log, 9), "=== quit 1 a\n+1ms x\n=== quit 2 b\n+2ms y\n=== quit 3 c\n+3ms z\n");
        assert_eq!(keep_last(log, 0), "");
        assert_eq!(keep_last("", 3), "");
        // 머리글이 없는 글은 토막이 아니다
        assert_eq!(keep_last("stray\nlines\n", 3), "");
    }

    #[test]
    fn writing_rotates_and_caps_a_block() {
        let dir = std::env::temp_dir().join(format!("quitlog-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quit.log");
        // 이 시험은 프로세스 전역 경로를 쓰므로 같은 이름의 시험이 하나뿐이어야 한다
        PATH.set(path.clone()).expect("the path is set once, by this test only");
        for n in 0..8 {
            begin(&format!("try{n}"));
            line("stage a");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(HEADER).count(), KEEP, "{text}");
        assert!(text.contains("try7") && text.contains("try3") && !text.contains("try2"), "{text}");
        for _ in 0..200 {
            line("spam");
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let last_block: Vec<&str> = text.lines().skip_while(|l| !l.contains("try7")).collect();
        assert_eq!(last_block.len(), 1 + MAX_LINES + 1, "header, {MAX_LINES} lines, one omitted marker");
        assert!(last_block.last().unwrap().ends_with("(more lines omitted)"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
