//! 탭이 스스로 `about:blank`로 바뀐 일의 흔적: `<데이터 폴더>/blank-nav.log`에 한 줄씩 남긴다. 제품 빌드에서도 늘 켜져 있다.
//!
//! 왜: 인트라넷 페이지가 커밋된 지 30ms 만에 `about:blank`로 바뀐 일이 있었는데(렌더러가 시작한 이동), 제품 빌드에는 진단 로그가 없어
//! 사이트·세션·확장 프로그램·탭리플의 스크립트 중 무엇이 보냈는지 가릴 수 없었다. 이 줄이 다음에 같은 일이 났을 때 그 판단의 재료가 된다.
//!
//! 언제 쓰나: 지금 커밋된 문서가 http(s) 페이지인 탭의 최상위 프레임이 `about:blank`로 가는 이동을 시작했을 때
//! (`Page.frameRequestedNavigation`: 렌더러가 시작한 이동만 온다. `Page.frameStartedNavigating`: 모든 이동, `loaderId`가 있다).
//! 같은 이동은 한 번만 쓴다: 줄은 `frameStartedNavigating`의 `loaderId`마다 하나다. 렌더러의 요청은 직전에 와서 그 이동에 "렌더러가 시작했다"는 이름표만 붙이고, 시작 이벤트가 오지 않은 요청(중단된 것)은 줄이 되지 않는다.
//! 안 쓰는 때: 시크릿 탭이나 기본 프로필이 아닌 문맥의 탭(문맥을 아직 모르는 탭 포함), 그리고 데이터 암호화 키를 받지 못해 이번 실행이 아무것도 디스크에 남기지 않는 때(`Vault::persistent`가 거짓).
//! 무엇을 쓰나: 시각(UTC), 탭 번호, 이유(`reason` 또는 `navigationType`), 시작한 쪽(`renderer`·`browser`), 이동 방식(`disposition`),
//! 지금 페이지의 **출처만**(`https://host`, 경로·쿼리·조각 없음), 그리고 직전 500ms 안에 컨트롤러가 그 탭에 보낸 평가·이동 명령(종류와 스크립트 **이름**만, 식의 내용은 없다).
//! 주소 전체·제목·페이지 글자는 쓰지 않는다. 파일은 소유자만 읽고(0600) `MAX_BYTES`를 넘으면 뒤쪽 절반만 남긴다. 쓰지 못해도 앱은 그대로 돈다.
//! 쓰기·줄이기(임시 파일을 0600으로 만들어 이름을 바꿔 덮는다)·데이터 지우기(`wipe`)는 한 잠금 아래에서만 한다: 지우는 도중에 줄이기가 옛 내용을 되살리지 못한다.
use crate::cdp::Sent;
use crate::controller::Inner;
use crate::doc::TabPrivacy;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 데이터 폴더 안의 파일 이름.
pub const FILE: &str = "blank-nav.log";
/// 이 크기를 넘으면 뒤쪽 `KEEP_BYTES`만 남긴다.
const MAX_BYTES: u64 = 256 * 1024;
const KEEP_BYTES: usize = 128 * 1024;
/// 컨트롤러가 보낸 명령을 이 시간 안의 것만 적는다.
const SENT_WINDOW: Duration = Duration::from_millis(500);
/// 렌더러의 요청이 같은 탭의 `frameStartedNavigating`(같은 이동)을 기다리는 시간. 이 안에 시작 이벤트가 오지 않으면 그 요청은 이름표를 붙일 이동이 없다.
const SAME_NAV: Duration = Duration::from_secs(3);
/// 탭마다 이미 쓴 `loaderId`를 이만큼 기억한다.
const SEEN_LOADERS: usize = 8;
/// 임시 파일 이름: 줄인 내용을 여기에 0600으로 쓴 뒤 로그 위로 옮긴다.
const TMP: &str = "blank-nav.log.tmp";

/// 한 탭의 이동 기억.
#[derive(Default)]
struct TabNav {
    /// 렌더러가 시작한 `about:blank` 이동의 요청(시각, 완성한 줄): 같은 이동의 시작 이벤트가 오면 이 줄을 쓴다.
    pending: Option<(Instant, String)>,
    /// 이미 쓴(또는 이름표를 붙여 쓴) 이동의 `loaderId`.
    loaders: VecDeque<String>,
}

/// `Page.frameStartedNavigating`이 와서 정한 일.
#[derive(Debug, PartialEq, Eq)]
enum Started {
    /// 이미 쓴 이동이다.
    Dup,
    /// 직전의 렌더러 요청이 이 이동이다: 그때 만든 줄을 쓴다.
    Renderer(String),
    /// 렌더러의 요청 없이 시작됐다(브라우저가 시작).
    Browser,
}

pub struct NavLog {
    dir: PathBuf,
    path: PathBuf,
    tabs: Mutex<HashMap<String, TabNav>>,
    /// 파일에 쓰기·줄이기·지우기는 모두 이 잠금 아래에서 한다. 값은 지운 횟수다: 지우기 전에 만든 줄은 지운 뒤에 쓰거나 맡기지 않는다.
    write: Mutex<u64>,
}

/// 한 줄에 들어갈 것.
pub struct BlankNav<'a> {
    pub tab: &'a str,
    pub reason: &'a str,
    pub initiator: &'a str,
    pub disposition: &'a str,
    /// 지금 커밋된 페이지의 주소(출처만 쓴다).
    pub from: &'a str,
    pub sends: &'a [Sent],
}

impl NavLog {
    pub fn new(dir: &Path) -> NavLog {
        NavLog { dir: dir.to_path_buf(), path: dir.join(FILE), tabs: Mutex::new(HashMap::new()), write: Mutex::new(0) }
    }

    fn append(&self, line: &str) {
        let _g = self.write.lock().unwrap_or_else(|e| e.into_inner());
        self.append_locked(line);
    }

    /// `write` 잠금을 쥔 채 부른다.
    fn append_locked(&self, line: &str) {
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_BYTES) {
            self.rotate();
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(&self.path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// 뒤쪽 절반만 남긴다: 0600 임시 파일에 쓴 뒤 로그 위로 옮긴다(옛 로그의 권한이 새 파일로 새지 않고, 쓰다 끊겨도 로그가 반쪽이 되지 않는다). 잠금을 쥔 채 부른다.
    fn rotate(&self) {
        let Ok(old) = std::fs::read_to_string(&self.path) else { return };
        let tmp = self.dir.join(TMP);
        let _ = std::fs::remove_file(&tmp);
        let written = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(tail(&old, KEEP_BYTES).as_bytes()));
        if written.is_ok() && std::fs::rename(&tmp, &self.path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// 데이터 지우기: 로그와 임시 파일을 지우고 탭 기억도 비운다. 쓰기·줄이기와 같은 잠금을 쥐므로 진행 중인 줄이기가 지운 내용을 되살리지 못한다.
    pub fn wipe(&self) {
        self.wipe_checked();
    }

    pub(crate) fn wipe_checked(&self) -> bool {
        let mut g = self.write.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        let log = crate::wipe::removed(std::fs::remove_file(&self.path));
        let tmp = crate::wipe::removed(std::fs::remove_file(self.dir.join(TMP)));
        self.tabs.lock().unwrap().clear();
        log && tmp
    }

    /// 탭이 닫혔다: 그 탭의 기억을 버린다.
    pub fn forget(&self, tab: &str) {
        self.tabs.lock().unwrap().remove(tab);
    }

    /// 지금까지 지운 횟수. 줄을 만들기 전에 읽어 `stash_if`·`record_start`에 넘긴다.
    fn generation(&self) -> u64 {
        *self.write.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `stash`와 같되, `epoch`을 읽은 뒤 지우기가 있었으면 버린다.
    fn stash_if(&self, epoch: u64, tab: &str, now: Instant, line: String) {
        let g = self.write.lock().unwrap_or_else(|e| e.into_inner());
        if *g == epoch {
            self.stash(tab, now, line);
        }
    }

    /// `about:blank`로 가는 이동의 시작을 맞추고 쓸 줄이 있으면 쓴다. 맞추기와 쓰기를 한 잠금 아래에서 해서, 그사이 지우기가 맡겨 둔 옛 줄을 되살리지 못한다.
    fn record_start(&self, epoch: u64, tab: &str, loader: Option<&str>, now: Instant, browser_line: impl FnOnce() -> String) {
        let g = self.write.lock().unwrap_or_else(|e| e.into_inner());
        if *g != epoch {
            return;
        }
        match self.started(tab, loader, now) {
            Started::Dup => {}
            Started::Renderer(line) => self.append_locked(&line),
            Started::Browser => self.append_locked(&browser_line()),
        }
    }

    /// 렌더러가 `about:blank`로 가는 이동을 요청했다: 같은 이동의 시작 이벤트가 올 때까지 줄을 쥐고 있는다.
    fn stash(&self, tab: &str, now: Instant, line: String) {
        self.tabs.lock().unwrap().entry(tab.to_string()).or_default().pending = Some((now, line));
    }

    /// 이 탭에 `about:blank`가 아닌 곳으로 가는 이동이 시작됐다: 기다리던 렌더러 요청은 그 이동이 아니었으니(중단됐다) 버린다.
    fn other_nav_started(&self, tab: &str) {
        if let Some(t) = self.tabs.lock().unwrap().get_mut(tab) {
            t.pending = None;
        }
    }

    /// `about:blank`로 가는 이동이 시작됐다(`loaderId`가 이동의 식별자다).
    fn started(&self, tab: &str, loader: Option<&str>, now: Instant) -> Started {
        let mut tabs = self.tabs.lock().unwrap();
        let t = tabs.entry(tab.to_string()).or_default();
        if let Some(l) = loader {
            if t.loaders.iter().any(|x| x == l) {
                return Started::Dup;
            }
            if t.loaders.len() >= SEEN_LOADERS {
                t.loaders.pop_front();
            }
            t.loaders.push_back(l.to_string());
        }
        match t.pending.take() {
            Some((at, line)) if now.saturating_duration_since(at) < SAME_NAV => Started::Renderer(line),
            _ => Started::Browser,
        }
    }
}

/// 이 탭의 이동을 적어도 되는가: 기본 프로필의 일반 탭이고(시크릿·다른 문맥·아직 모르는 탭은 아니다), 이번 실행이 디스크에 남기는 중이다.
fn may_log(privacy: TabPrivacy, persistent: bool) -> bool {
    privacy == TabPrivacy::Regular && persistent
}

/// `content`의 뒤쪽 `keep` 바이트쯤을 줄 경계에서 자른 글.
fn tail(content: &str, keep: usize) -> &str {
    if content.len() <= keep {
        return content;
    }
    let mut from = content.len() - keep;
    while !content.is_char_boundary(from) {
        from += 1;
    }
    match content[from..].find('\n') {
        Some(i) => &content[from + i + 1..],
        None => "",
    }
}

fn is_web(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://")
}

/// 주소의 출처(`https://host[:port]`)만. 읽을 수 없으면 `?`.
pub fn origin_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u.origin().ascii_serialization(),
        _ => "?".into(),
    }
}

/// 한 낱말로 쓸 수 있는 글자만 남긴다(브라우저가 준 값이라도 줄바꿈·공백이 섞여 줄이 깨지지 않게).
fn word(s: &str) -> String {
    let w: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).take(48).collect();
    if w.is_empty() { "-".into() } else { w }
}

/// `2026-12-04T07:10:04.123Z`: 유닉스 시각(ms)을 UTC 날짜·시각으로(윤초 없음, 1970년 이후).
pub fn utc_stamp(ms: u64) -> String {
    let (secs, milli) = (ms / 1000, ms % 1000);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // 날짜: Howard Hinnant의 civil_from_days
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// 한 줄(끝의 줄바꿈 포함).
pub fn format_line(ms: u64, now: Instant, e: &BlankNav) -> String {
    let ctl = if e.sends.is_empty() {
        "none".to_string()
    } else {
        e.sends
            .iter()
            .map(|s| {
                let what = if s.name.is_empty() { s.kind.to_string() } else { format!("{}:{}", s.kind, s.name) };
                format!("{what}@-{}ms", now.saturating_duration_since(s.at).as_millis())
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{} blank-nav tab={} reason={} initiator={} disposition={} from={} controller_sent_in_500ms={ctl}\n",
        utc_stamp(ms),
        word(e.tab),
        word(e.reason),
        word(e.initiator),
        word(e.disposition),
        origin_of(e.from)
    )
}

impl Inner {
    /// 주 프레임의 이동 이벤트(`Page.frameRequestedNavigation`·`Page.frameStartedNavigating`)를 본다: 커밋된 http(s) 페이지에서 `about:blank`로 가는 이동이면 한 줄 남긴다.
    /// 이벤트가 오는 때에는 탭의 주소가 아직 이동 전의 페이지다.
    pub(crate) fn note_blank_nav(&self, tab: &str, session: &str, method: &str, params: &Value) {
        let renderer = method == "Page.frameRequestedNavigation";
        let Some(to) = params.get("url").and_then(Value::as_str) else { return };
        let epoch = self.navlog.generation();
        let (privacy, from) = {
            let st = self.st.lock().unwrap();
            (crate::doc::privacy_of(&st, tab), st.tabs.get(tab).map(|t| t.url.clone()).unwrap_or_default())
        };
        if !may_log(privacy, self.store.vault().persistent()) {
            return;
        }
        if !to.starts_with("about:blank") {
            if !renderer {
                self.navlog.other_nav_started(tab);
            }
            return;
        }
        if !is_web(&from) {
            return;
        }
        let now = Instant::now();
        let text = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("-");
        let build = |reason: &str, initiator: &str| {
            let sends = self.cdp.recent_sends(session, SENT_WINDOW);
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
            format_line(ms, now, &BlankNav { tab, reason, initiator, disposition: text("disposition"), from: &from, sends: &sends })
        };
        if renderer {
            // 새 탭·새 창으로 여는 요청은 이 탭의 이동이 아니다
            if text("disposition") != "currentTab" {
                return;
            }
            let line = build(text("reason"), "renderer");
            self.navlog.stash_if(epoch, tab, now, line);
            return;
        }
        self.navlog.record_start(epoch, tab, params.get("loaderId").and_then(Value::as_str), now, || build(text("navigationType"), "browser"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(at: Instant, kind: &'static str, name: &'static str) -> Sent {
        Sent { at, kind, name }
    }

    #[test]
    fn only_the_origin_of_the_page_reaches_the_line() {
        assert_eq!(origin_of("https://example.com/a/b?token=secret#frag"), "https://example.com");
        assert_eq!(origin_of("http://user:pw@intra.local:8080/x?y=1"), "http://intra.local:8080");
        assert_eq!(origin_of("about:blank"), "?");
        let now = Instant::now();
        let sends = [sent(now, "evaluate", "revive")];
        let line = format_line(0, now, &BlankNav { tab: "T1\nX", reason: "scriptInitiated", initiator: "renderer", disposition: "currentTab", from: "https://intra.example/secret/path?q=1", sends: &sends });
        assert!(!line.contains("secret") && !line.contains("q=1"), "{line}");
        assert!(line.starts_with("1970-01-01T00:00:00.000Z blank-nav tab=T1X reason=scriptInitiated initiator=renderer disposition=currentTab from=https://intra.example "), "{line}");
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn sends_are_listed_by_name_and_age_only() {
        let now = Instant::now();
        let sends = [sent(now - Duration::from_millis(120), "evaluate", "metrics"), sent(now - Duration::from_millis(30), "navigate", "")];
        let line = format_line(1_796_368_204_123, now, &BlankNav { tab: "T", reason: "r", initiator: "browser", disposition: "-", from: "https://a.example/", sends: &sends });
        assert!(line.ends_with("controller_sent_in_500ms=evaluate:metrics@-120ms,navigate@-30ms\n"), "{line}");
        let none = format_line(0, now, &BlankNav { tab: "T", reason: "r", initiator: "renderer", disposition: "-", from: "https://a.example/", sends: &[] });
        assert!(none.ends_with("controller_sent_in_500ms=none\n"), "{none}");
    }

    #[test]
    fn timestamps_are_utc_dates() {
        assert_eq!(utc_stamp(1_796_368_204_123), "2026-12-04T07:10:04.123Z");
        assert_eq!(utc_stamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_big_file_keeps_only_whole_tail_lines() {
        let all: String = (0..100).map(|i| format!("line {i:03}\n")).collect();
        let t = tail(&all, 50);
        assert!(t.len() <= 50 && t.ends_with("line 099\n") && t.starts_with("line "), "{t:?}");
        assert_eq!(tail("short\n", 50), "short\n");
    }

    #[test]
    fn the_file_is_private_and_stays_small() {
        let dir = std::env::temp_dir().join(format!("navlog-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = NavLog::new(&dir);
        let line = "x".repeat(1023) + "\n";
        for _ in 0..(MAX_BYTES as usize / 1024 + 40) {
            log.append(&line);
        }
        let len = std::fs::metadata(dir.join(FILE)).unwrap().len();
        assert!(len <= MAX_BYTES + 2048, "{len}");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("navlog-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_regular_tabs_on_a_persisting_run_are_logged() {
        assert!(may_log(TabPrivacy::Regular, true));
        assert!(!may_log(TabPrivacy::Private, true), "incognito tab");
        assert!(!may_log(TabPrivacy::Unknown, true), "tab whose context is not known yet");
        assert!(!may_log(TabPrivacy::Regular, false), "memory-only run (no key)");
        assert!(!may_log(TabPrivacy::Private, false));
    }

    #[test]
    fn a_line_built_before_a_wipe_is_never_written_after_it() {
        let dir = scratch("wipe-epoch");
        let log = NavLog::new(&dir);
        let t0 = Instant::now();
        // 렌더러 요청 줄을 만드는 사이 지우기
        let epoch = log.generation();
        log.wipe();
        log.stash_if(epoch, "T", t0, "old-origin\n".into());
        log.record_start(log.generation(), "T", Some("L1"), t0, || "browser\n".into());
        // 맡겨 둔 줄을 꺼내기 직전에 지우기
        let epoch = log.generation();
        log.stash_if(epoch, "T", t0, "old-origin\n".into());
        log.wipe();
        log.record_start(epoch, "T", Some("L2"), t0, || "browser\n".into());
        assert!(!dir.join(FILE).exists(), "pre-wipe line came back");
        // 지운 뒤에 시작한 이동은 적힌다
        log.record_start(log.generation(), "T", Some("L3"), t0, || "after\n".into());
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "after\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_replaces_the_log_with_a_private_file_and_leaves_no_temp() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("rotate");
        let path = dir.join(FILE);
        // 권한이 열린 큰 옛 로그
        let big: String = (0..(MAX_BYTES as usize / 100 + 50)).map(|i| format!("{i:098}\n")).collect();
        std::fs::write(&path, &big).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let log = NavLog::new(&dir);
        log.append("last line\n");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() < MAX_BYTES as usize && text.ends_with("last line\n"), "{}", text.len());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "rotated log must not keep the old mode");
        assert!(!dir.join(TMP).exists(), "temp file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wipe_deletes_the_log_even_while_other_threads_write_and_rotate() {
        let dir = scratch("wipe");
        let log = std::sync::Arc::new(NavLog::new(&dir));
        let line = "y".repeat(2047) + "\n";
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let (log, line) = (log.clone(), line.clone());
                std::thread::spawn(move || (0..400).for_each(|_| log.append(&line)))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(20));
        log.wipe();
        writers.into_iter().for_each(|w| w.join().unwrap());
        // 지운 뒤에 쓴 줄만 남을 수 있다: 줄이기가 지운 내용을 되살리지 않았다면 파일은 온전한 줄들만 든다
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        assert!(text.lines().all(|l| l.len() == 2047), "a rotation resurrected or tore content");
        assert!(!dir.join(TMP).exists());
        log.wipe();
        assert!(!dir.join(FILE).exists() && !dir.join(TMP).exists());
        log.append("after\n");
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "after\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_line_per_navigation_and_an_aborted_request_masks_nothing() {
        let dir = scratch("dedupe");
        let log = NavLog::new(&dir);
        let t0 = Instant::now();
        // 렌더러가 요청 -> 같은 이동의 시작: 렌더러 이름표가 붙은 한 줄
        log.stash("T", t0, "renderer-line\n".into());
        assert_eq!(log.started("T", Some("L1"), t0), Started::Renderer("renderer-line\n".into()));
        // 같은 loaderId가 다시 오면 쓰지 않는다
        assert_eq!(log.started("T", Some("L1"), t0), Started::Dup);
        // 요청이 중단됐고(시작 이벤트 없음) 곧 다른 이동이 blank로 시작: 다른 loaderId라 쓴다(브라우저가 시작한 이동)
        log.stash("T", t0, "aborted\n".into());
        log.other_nav_started("T");
        assert_eq!(log.started("T", Some("L2"), t0), Started::Browser);
        // 오래 묵은 요청은 이름표를 붙이지 않는다
        log.stash("T", t0, "stale\n".into());
        assert_eq!(log.started("T", Some("L3"), t0 + SAME_NAV), Started::Browser);
        // 탭마다 따로, 탭이 닫히면 잊는다
        assert_eq!(log.started("U", Some("L1"), t0), Started::Browser);
        log.forget("T");
        assert!(log.tabs.lock().unwrap().get("T").is_none());
        assert_eq!(log.started("T", Some("L1"), t0), Started::Browser);
        // 기억하는 loaderId는 한도가 있다
        for i in 0..(SEEN_LOADERS + 3) {
            log.started("V", Some(&format!("n{i}")), t0);
        }
        assert_eq!(log.tabs.lock().unwrap()["V"].loaders.len(), SEEN_LOADERS);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
