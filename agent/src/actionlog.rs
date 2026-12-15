//! 에이전트 동작 기록: `<data_dir>/agent.log`(0600)에 한 줄에 기록 하나. 5MB가 넘으면 `agent.log.1`로 넘기고 새로 시작한다.
//! 입력한 글자·평가한 식 같은 내용은 남기지 않고 길이만 남긴다(비밀번호가 섞일 수 있다).
//! 주소는 남기지 않고 사이트 이름(등록 가능한 도메인)만 남긴다: 주소에는 OAuth 코드, 로그인 링크 토큰, 검색어가 실릴 수 있다.
//! 줄마다 요청한 클라이언트의 짧은 id(`client`)와 작업공간(`ws`)이 붙어 `tabripple activity`가 작업공간별로 요약한다.
//! 사이트 이름만으로도 방문한 곳이 드러나므로 줄마다 컨트롤러의 금고(`tabripple_core::vault`)로 암호화한다(`TRV1:` + base64). 읽기는 `read_lines`.
//! 키가 없는 실행(키체인 거부)은 기록을 남기지 않는다. 암호화 이전 판이 남긴 평문 기록은 처음 열 때 지운다.
use serde_json::{Map, Value, json};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use tabripple_core::vault::{self, Vault};

const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// 기록 줄의 암호 이름(AAD).
const LABEL: &str = vault::AGENT_LOG_LABEL;

pub struct ActionLog {
    path: PathBuf,
    vault: Vault,
    lock: Mutex<()>,
}

/// 주소 대신 남기는 사이트 이름(http(s)면 등록 가능한 도메인, 아니면 스킴만).
pub fn site_label(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u.host_str().map(crate::privacy::site_of).unwrap_or_default(),
        Ok(u) => format!("{}:", u.scheme()),
        Err(_) => "(invalid)".into(),
    }
}

/// 기록에 남겨도 되는 매개변수만 추린다.
pub fn redact(params: &Value) -> Value {
    let Some(obj) = params.as_object() else { return json!({}) };
    let mut out = Map::new();
    for (k, v) in obj {
        match (k.as_str(), v) {
            ("text" | "expression" | "value", Value::String(s)) => {
                out.insert(format!("{k}_chars"), json!(s.chars().count()));
            }
            ("url", Value::String(s)) => {
                out.insert("site".into(), json!(site_label(s)));
            }
            (_, Value::String(s)) if s.chars().count() > 300 => {
                out.insert(k.clone(), json!(format!("{}…", s.chars().take(300).collect::<String>())));
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// 기록에 남길 오류 메시지에서 입력 값(`text`·`expression`·`value`)이 그대로 들어간 자리를 가린다.
/// 값은 따옴표·이스케이프를 거쳐 들어갈 수 있어 원문, JSON 이스케이프, Debug 이스케이프를 모두 찾는다. 세 글자 미만은 메시지를 망가뜨리므로 건너뛴다.
pub fn scrub(message: &str, params: &Value) -> String {
    let mut out = message.to_string();
    let Some(obj) = params.as_object() else { return out };
    for (k, v) in obj {
        let (true, Value::String(secret)) = (matches!(k.as_str(), "text" | "expression" | "value" | "url"), v) else { continue };
        if secret.chars().count() < 3 {
            continue;
        }
        let strip = |s: String| s.trim_matches('"').to_string();
        let mut forms = vec![secret.clone(), strip(serde_json::to_string(secret).unwrap_or_default()), strip(format!("{secret:?}"))];
        // 주소는 정리된 형태(`Url::to_string`)로 메시지에 들어갈 수 있다
        if k == "url" {
            if let Ok(u) = url::Url::parse(secret.trim()) {
                forms.push(u.to_string());
            }
        }
        forms.dedup();
        // 긴 것부터 바꿔야 이스케이프된 형태가 먼저 지워진다
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        for f in forms.into_iter().filter(|f| !f.is_empty()) {
            out = out.replace(&f, "[redacted]");
        }
    }
    out
}

/// 첫 줄이 암호화한 기록 줄이 아닌 파일(옛 평문 기록)이면 지운다.
fn remove_if_plaintext(path: &std::path::Path) {
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(path) else { return };
    let mut first = String::new();
    if std::io::BufReader::new(f).read_line(&mut first).is_ok() && !first.is_empty() && !vault::is_sealed_line(&first) {
        let _ = std::fs::remove_file(path);
    }
}

impl ActionLog {
    pub fn new(path: PathBuf, vault: Vault) -> ActionLog {
        remove_if_plaintext(&path);
        remove_if_plaintext(&path.with_extension("log.1"));
        ActionLog { path, vault, lock: Mutex::new(()) }
    }

    /// Opens a log only to read it (`read_all_lines`): unlike `new`, it removes no file (the app's sync reads the log, and must not do what the agent's start does).
    pub fn reader(path: PathBuf, vault: Vault) -> ActionLog {
        ActionLog { path, vault, lock: Mutex::new(()) }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// 한 줄을 남긴다. `extra`의 칸(클라이언트, 작업공간)은 그대로 덧붙인다.
    pub fn record(&self, method: &str, params: &Value, outcome: &str, ms: u128, extra: Value) {
        let mut line = json!({
            "ts": tabripple_core::util::now_ms(), "method": method, "params": redact(params), "outcome": outcome, "ms": ms as u64,
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            if !v.is_null() {
                line[k] = v.clone();
            }
        }
        let Some(sealed) = self.vault.seal_line(LABEL, &line.to_string()) else { return };
        let _guard = self.lock.lock().unwrap();
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&self.path) {
            let _ = writeln!(f, "{sealed}");
        }
    }

    /// 지금 기록 파일(`agent.log`)의 줄들을 풀어 돌려준다. 열리지 않는 줄(다른 키, 깨짐)은 건너뛴다.
    pub fn read_lines(&self) -> Vec<String> {
        self.read_file(&self.path)
    }

    /// 넘긴 기록(`agent.log.1`)과 지금 기록의 줄들을 오래된 것부터 풀어 돌려준다(`tabripple activity`).
    pub fn read_all_lines(&self) -> Vec<String> {
        let mut lines = self.read_file(&self.path.with_extension("log.1"));
        lines.extend(self.read_lines());
        lines
    }

    fn read_file(&self, path: &std::path::Path) -> Vec<String> {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines().filter_map(|l| self.vault.open_line(LABEL, l)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_and_expressions_are_logged_by_length_only() {
        let r = redact(&json!({"ref": "e3", "text": "hunter2", "submit": true, "expression": "document.cookie", "url": "https://a.com"}));
        assert_eq!(r, json!({"ref": "e3", "text_chars": 7, "submit": true, "expression_chars": 15, "site": "a.com"}));
        let r = redact(&json!({"url": "https://login.news.example.co.kr/cb?code=OAUTH-SECRET#tok"}));
        assert_eq!(r, json!({"site": "example.co.kr"}));
        assert_eq!(site_label("file:///Users/me/x"), "file:");
        let m = scrub("navigation to https://a.com/x%20y?t=SECRET failed", &json!({"url": "https://a.com/x y?t=SECRET"}));
        assert!(!m.contains("SECRET"), "{m}");
    }

    #[test]
    fn input_values_are_scrubbed_from_logged_messages() {
        let p = json!({"for": "text", "value": "pa\"ss word-9", "expression": "document.cookie", "text": "hunter2", "ref": "e3"});
        let m = scrub(r#"timed out waiting for text "pa\"ss word-9"; no option matching "pa\"ss word-9" in document.cookie: hunter2 e3"#, &p);
        assert!(!m.contains("word-9") && !m.contains("document.cookie") && !m.contains("hunter2"), "{m}");
        assert!(m.contains("e3") && m.contains("[redacted]"), "{m}");
        // 짧은 값은 메시지를 망가뜨리지 않도록 건너뛴다
        assert_eq!(scrub("failed on ab", &json!({"value": "ab"})), "failed on ab");
    }

    #[test]
    fn lines_are_appended_and_rotated() {
        let dir = std::env::temp_dir().join(format!("tra-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = ActionLog::new(dir.join("agent.log"), Vault::default());
        log.record("page.click", &json!({"ref": "e1"}), "ok", 12, json!({ "client": "abcd1234", "ws": "w1", "none": null }));
        log.record("page.type", &json!({"ref": "e2", "text": "secret", "url": "https://bank.example/"}), "error: denied", 3, json!({}));
        let text = log.read_lines().join("\n");
        assert_eq!(log.read_lines().len(), 2);
        assert!(!text.contains("secret") && text.contains("text_chars") && text.contains("\"site\":\"bank.example\""));
        assert!(text.contains("\"client\":\"abcd1234\"") && text.contains("\"ws\":\"w1\"") && !text.contains("none"), "{text}");
        // 디스크에는 암호문만 있고, 파일은 소유자 전용이다
        let raw = std::fs::read_to_string(log.path()).unwrap();
        assert!(!raw.contains("page.type") && !raw.contains("bank.example") && !raw.contains("abcd1234") && raw.lines().all(vault::is_sealed_line));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(log.path()).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::write(log.path(), vec![b'x'; (MAX_BYTES + 1) as usize]).unwrap();
        log.record("tabs.list", &json!({}), "ok", 1, json!({}));
        assert!(dir.join("agent.log.1").exists());
        assert_eq!(log.read_lines().len(), 1);
        // 넘긴 파일의 열리지 않는 줄은 건너뛰고, 열리는 줄은 지금 기록 앞에 온다
        assert_eq!(log.read_all_lines().len(), 1);
        let sealed = Vault::default().seal_line(LABEL, "{\"method\":\"older\"}").unwrap();
        std::fs::write(dir.join("agent.log.1"), format!("{sealed}\n")).unwrap();
        let all = log.read_all_lines();
        assert!(all.len() == 2 && all[0].contains("older") && all[1].contains("tabs.list"), "{all:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 옛 판의 평문 기록은 처음 열 때 지우고, 키가 없는 실행은 기록을 남기지 않는다.
    #[test]
    fn plaintext_logs_are_removed_and_keyless_runs_write_nothing() {
        let dir = std::env::temp_dir().join(format!("tra-log-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.log"), "{\"method\":\"tabs.open\",\"params\":{\"url\":\"https://old.example/\"}}\n").unwrap();
        std::fs::write(dir.join("agent.log.1"), "{\"method\":\"tabs.open\"}\n").unwrap();
        let log = ActionLog::new(dir.join("agent.log"), Vault::memory_only());
        assert!(!dir.join("agent.log").exists() && !dir.join("agent.log.1").exists());
        log.record("tabs.open", &json!({"url": "https://new.example/"}), "ok", 1, json!({}));
        assert!(!dir.join("agent.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
