//! 작업공간 화면(덮는 화면)이 열리고 닫힌 까닭: `<프로필>/tabripple/overlay.log`에 한 줄씩 남긴다.
//!
//! 왜: 덮는 화면이 "저절로" 닫힌다는 제보가 있었는데 제품 빌드에는 진단 로그가 없어(`trace::set_file`은 시험 번들에서만 켜진다) 어느 길로 닫혔는지 알 수 없었다.
//! 적는 글은 이 앱의 코드가 만든 고정된 문장(닫힌 까닭, 조종권 상태 이름)뿐이다. 주소·제목·작업공간 이름·페이지 글자는 적지 않는다.
//! 줄마다 `<유닉스 초> <글>`이고, 파일이 `MAX_LINES`줄을 넘으면 뒤쪽 `KEEP_LINES`줄만 남긴다. 파일은 소유자만 읽는다(0600). 쓰지 못해도 앱은 그대로 돈다.
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LINES: usize = 400;
const KEEP_LINES: usize = 200;

static PATH: OnceLock<PathBuf> = OnceLock::new();
static WRITE: Mutex<()> = Mutex::new(());

/// 파일 자리를 정한다(앱이 켜질 때 한 번). `dir`은 `<프로필>/tabripple`.
pub fn init(dir: &Path) {
    let _ = PATH.set(dir.join("overlay.log"));
}

/// 한 줄 덧붙인다. `msg`는 고정된 글이어야 한다(사용자·페이지 내용을 넣지 않는다).
pub fn line(msg: &str) {
    let Some(path) = PATH.get() else { return };
    let _g = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let mut text = trimmed(&old);
    text.push_str(&format!("{secs} {}\n", one_line(msg)));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(path) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// 파일이 너무 길면 뒤쪽만 남긴 글.
fn trimmed(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() < MAX_LINES {
        return content.to_string();
    }
    let mut out = lines[lines.len() - KEEP_LINES..].join("\n");
    out.push('\n');
    out
}

/// 줄바꿈이 섞인 글을 한 줄로.
fn one_line(msg: &str) -> String {
    msg.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_log_keeps_only_its_tail_and_lines_stay_single() {
        let long: String = (0..MAX_LINES).map(|i| format!("{i} x\n")).collect();
        let t = trimmed(&long);
        assert_eq!(t.lines().count(), KEEP_LINES);
        assert!(t.starts_with(&format!("{} x", MAX_LINES - KEEP_LINES)));
        assert_eq!(trimmed("a\nb\n"), "a\nb\n");
        assert_eq!(one_line("a\nb\rc"), "a b c");
    }
}
