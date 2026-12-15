//! 라이브 앱: 숨겨져 있어도 계속 바뀌는 페이지(메일·메신저·알림을 쓰는 사이트). 복사본으로 바꾸면 새 소식이 멈추므로 동결하지 않는다.
//!
//! 알아내는 신호(둘 다 페이지가 실제로 한 일이다. 사이트 이름 목록으로 짐작하지 않는다):
//! - 숨겨진 채로 제목이 바뀐다: 안 읽은 수("(3) 받은편지함"). 숨긴 직후(5초 안)·불러오는 중·주소가 바뀐 지 30초 안의 변화는 세지 않는다
//!   (탭을 숨길 때 제목을 바꾸는 사이트, 뒤에서 열린 탭이 늦게 제목을 정하는 경우).
//!   안 읽은 수가 아니라 글자만 바뀐 제목은 한 번으로는 증거가 못 되지만(불러오기가 끝나 제목을 정하는 SPA), 새 소식을 알리는 글로 바뀌었거나(`message_like`),
//!   그 탭에 열려 있는 실시간 연결(WebSocket·EventSource·응답이 오래 안 오는 롱 폴링)이 있으면 한 번이어도 신호다(`focus::watch_target_verdict`). 그 밖에는 10분 안에 세 번 되풀이될 때만 센다.
//! - 사용자가 그 사이트에 알림을 허용했다(`Notification.permission === "granted"`): 페이지가 살아 있어야 알림을 띄우는 사이트가 있다.
//!
//! 예외는 사이트 전체가 아니라 **신호를 보인 그 탭**에만 건다(`focus::refresh_live_flags`): 같은 사이트의 다른 탭은 일반 탭이다.
//! 알아낸 호스트는 `<data_dir>/live_apps.json`에 "알아 둔 사이트"로 남아 설정 화면에 보이고, 다시 켠 직후 그 사이트의 탭이 신호를 보이기 전까지
//! 잠시(`tuning::LIVE_PROBATION_MS`) 말미를 받는 데 쓰인다. 30일 동안 신호가 다시 없으면 잊는다.
//! 호스트 목록은 사용자가 자주 가는 사이트라서 세션·보관 목록처럼 금고(`vault`)로 암호화해 쓴다. 시크릿 탭의 사이트는 넣지 않는다(`focus`).
use crate::util::is_http;
use crate::vault::Vault;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const FILE: &str = "live_apps.json";
/// 파일의 암호 이름(`vault`의 AAD).
const LABEL: &str = "live-apps";
/// 숨긴 뒤 이 시간이 지나서 바뀐 제목만 센다.
pub const HIDDEN_FOR_MS: u64 = 5_000;
/// 주소가 바뀐(문서를 불러온) 뒤 이 시간이 지나서 바뀐 제목만 센다.
pub const SETTLED_FOR_MS: u64 = 30_000;
/// 신호가 이만큼 다시 없으면 잊는다.
pub const TTL_MS: u64 = 30 * 24 * 3600 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// 숨겨진 채로 제목이 바뀌었다.
    TitleWhileHidden,
    /// 알림 권한이 허용돼 있다.
    Notifications,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub reason: Reason,
    /// 처음 알아낸 시각(유닉스 ms).
    pub since: u64,
    /// 마지막으로 신호를 본 시각.
    pub seen: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    hosts: BTreeMap<String, Entry>,
}

/// 알아낸 호스트 목록. 경로가 없거나 금고에 키가 없으면 메모리에만 둔다.
#[derive(Default)]
pub struct LiveApps {
    path: Option<PathBuf>,
    vault: Vault,
    // If unlink failed, only signals observed after the wipe belong to this run.
    discard_prior: bool,
    hosts: BTreeMap<String, Entry>,
}

/// 라이브 앱 파일을 풀어 읽는다(시험 구동기처럼 앱 밖에서 같은 키로 볼 때). 열리지 않으면 빈 목록.
pub fn load(vault: &Vault, path: &Path) -> Vec<(String, Entry)> {
    crate::archive::load_json::<File>(vault, path, LABEL).map(|f| f.hosts.into_iter().collect()).unwrap_or_default()
}

/// 주소의 호스트(소문자). http(s)가 아니면 None.
pub fn host_of(url: &str) -> Option<String> {
    if !is_http(url) {
        return None;
    }
    url::Url::parse(url).ok()?.host_str().map(|h| h.to_ascii_lowercase())
}

impl LiveApps {
    /// 파일에서 읽고, 오래된 항목은 버린다. 암호화 이전 판의 평문 파일은 읽은 뒤 암호화해 다시 쓴다(키가 없으면 지운다, `archive::load_json`).
    pub fn open(path: PathBuf, vault: Vault, now: u64) -> LiveApps {
        if crate::wipe::was_wiped(&path) {
            return LiveApps { path: Some(path), vault, hosts: BTreeMap::new(), discard_prior: true };
        }
        let file: File = crate::archive::load_json(&vault, &path, LABEL).unwrap_or_default();
        let mut hosts = file.hosts;
        hosts.retain(|_, e| now.saturating_sub(e.seen) < TTL_MS);
        LiveApps { path: Some(path), vault, hosts, discard_prior: false }
    }

    /// 키를 늦게 받았다(`Vault::retry`): 디스크의 옛 목록을 불러와 지금 목록과 합쳐 쓴다(호스트마다 더 최근 신호를 남긴다). 옛 목록을 덮어쓰지 않는다.
    pub fn merge_from_disk(&mut self, now: u64) {
        if self.discard_prior {
            self.save();
            return;
        }
        let Some(path) = &self.path else { return };
        let disk: File = crate::archive::load_json(&self.vault, path, LABEL).unwrap_or_default();
        for (host, e) in disk.hosts {
            if now.saturating_sub(e.seen) >= TTL_MS {
                continue;
            }
            match self.hosts.get(&host) {
                Some(mine) if mine.seen >= e.seen => {}
                _ => {
                    self.hosts.insert(host, e);
                }
            }
        }
        self.save();
    }

    /// 지금 목록을 파일에 쓴다. 쓰기가 막혀 있어(`Vault::retry_held`) 합친 목록을 못 썼다면 쓰기가 열린 뒤 부른다.
    pub fn flush(&self) {
        self.save();
    }

    /// 목록을 모두 비우고 파일도 지운다(`Controller::wipe_all`). 지운 호스트 수.
    pub fn clear(&mut self) -> usize {
        self.clear_checked().0
    }

    pub(crate) fn clear_checked(&mut self) -> (usize, bool) {
        let n = self.hosts.len();
        self.hosts.clear();
        let cleared = self.path.as_ref().is_none_or(|path| crate::wipe::remove_record(path));
        self.discard_prior = !cleared;
        (n, cleared)
    }

    pub fn contains_url(&self, url: &str) -> bool {
        host_of(url).is_some_and(|h| self.hosts.contains_key(&h))
    }

    /// 신호를 봤다. 처음 알아낸 호스트면 true. 파일에 곧바로 남긴다(마지막으로 본 시각은 하루에 한 번만 써서 디스크를 덜 쓴다).
    pub fn note(&mut self, url: &str, reason: Reason, now: u64) -> bool {
        let Some(host) = host_of(url) else { return false };
        let (fresh, dirty) = match self.hosts.get_mut(&host) {
            Some(e) => {
                let stale = now.saturating_sub(e.seen) >= 24 * 3600 * 1000;
                e.seen = now;
                (false, stale)
            }
            None => {
                self.hosts.insert(host, Entry { reason, since: now, seen: now });
                (true, true)
            }
        };
        if dirty {
            self.save();
        }
        fresh
    }

    /// 사용자가 이 호스트를 목록에서 뺐다(설정 화면). 있었으면 true.
    pub fn forget(&mut self, host: &str) -> bool {
        let had = self.hosts.remove(&host.trim().to_ascii_lowercase()).is_some();
        if had {
            self.save();
        }
        had
    }

    pub fn list(&self) -> Vec<(String, Entry)> {
        self.hosts.iter().map(|(h, e)| (h.clone(), e.clone())).collect()
    }

    /// 금고로 암호화해 쓴다. 키가 없는 실행이면 쓰지 않는다(목록은 이번 실행 동안 메모리에만 있다).
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let file = File { hosts: self.hosts.clone() };
        if let Ok(b) = serde_json::to_vec(&file) {
            if let Err(e) = self.vault.write(path, LABEL, &b) {
                crate::trace::log(format!("live apps not saved: {e}"));
            }
        }
    }
}

/// 탭 대상 정보가 바뀐 한 번(주소·제목의 이전 값과 새 값, 그때의 탭 상태).
pub struct TitleChange<'a> {
    pub old_url: &'a str,
    pub new_url: &'a str,
    pub old_title: &'a str,
    pub new_title: &'a str,
    pub visible: bool,
    pub loading: bool,
    /// 탭이 마지막으로 활성이던 시각(숨긴 시각).
    pub last_active: u64,
    /// 주소가 마지막으로 바뀐 시각.
    pub nav_at: u64,
}

/// 제목에서 "안 읽은 수" 표지(숫자, 괄호, `+`, `*`, 점)를 떼고 공백을 정리한 모양.
fn unread_shape(t: &str) -> String {
    let kept: String = t.chars().filter(|c| !c.is_ascii_digit() && !"()[]{}+*•●·‧".contains(*c)).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 제목이 "안 읽은 수"만 바뀌었는가("Inbox" → "(1) Inbox", "(2) Chat" → "(3) Chat", "Discord" → "• Discord"). 메일·메신저가 숨겨진 채 하는 변화다.
/// 이것은 한 번만 봐도 신호다. 글자가 바뀐 제목(불러오기가 끝나 제목을 정하는 SPA, 화면 안 내용에 따라 제목을 바꾸는 페이지)은 라이브 앱의 증거가 못 된다:
/// 그런 변화는 되풀이될 때만 센다(`Controller`의 `title_noise`, `TITLE_NOISE_COUNT`).
pub fn count_like(old: &str, new: &str) -> bool {
    old != new && unread_shape(old) == unread_shape(new)
}

/// 새 제목이 새 소식(메시지·알림·답장 …)을 알리는 글인가: "Chat" → "New message from Alice". 이전 제목에 이미 있던 낱말은 세지 않는다
/// (사이트 이름에 든 "Chat"이 늘 신호가 되지 않게). 숫자 없이 글자만 바뀐 제목이라도 이런 글이면 한 번만 봐도 신호다.
/// 불러오기가 끝나 제목을 정하는 SPA("Orders" → "Orders - Play Console")는 이런 낱말이 없어 신호가 아니다.
pub fn message_like(old: &str, new: &str) -> bool {
    // 낱말 "new"·"새" 하나는 세지 않는다: 숨겨진 뉴스 페이지의 제목이 "New transit plan approved"로 돌아도 메신저가 아니다.
    // 새 소식은 메시지·알림 같은 낱말이나 "new mail"처럼 소식의 종류를 함께 밝힌 말로만 알아본다.
    // "new"·"새"가 소식의 종류 바로 앞에 붙은 말("new message", "새 알림")은 이전 제목에 같은 말이 없을 때 센다:
    // "Messages" → "New message – Messages"는 새 제목에 "message"가 이미 있어도 새 소식이다.
    const WORDS: [&str; 33] = [
        "message", "notification", "unread", "mention", "reply", "chat", "new mail", "new email", "메시지", "메세지", "알림", "읽지 않", "답장", "답글", "댓글", "채팅", "새 소식", "새 메일",
        "new message", "new notification", "new mention", "new reply", "new replies", "new chat", "new alert", "new dm", "새 메시지", "새 메세지", "새 알림", "새 답장", "새 답글", "새 댓글", "새 채팅",
    ];
    let (old, new) = (old.to_lowercase(), new.to_lowercase());
    WORDS.iter().any(|w| new.contains(w) && !old.contains(w))
}

/// 숫자 말고 글자가 바뀐 제목 변화가 이만큼 되풀이되면(`TITLE_NOISE_WINDOW_MS` 안에) 신호로 센다("새 메시지!" 와 원래 제목이 번갈아 깜박이는 탭).
pub const TITLE_NOISE_COUNT: usize = 3;
pub const TITLE_NOISE_WINDOW_MS: u64 = 10 * 60 * 1000;

/// 숨겨진 채로 제목이 바뀐 신호인가.
pub fn title_signal(c: &TitleChange, now: u64) -> bool {
    c.old_title != c.new_title
        && !c.old_title.trim().is_empty()
        && !c.new_title.trim().is_empty()
        && c.old_url == c.new_url
        && is_http(c.new_url)
        && !c.visible
        && !c.loading
        && now.saturating_sub(c.last_active) >= HIDDEN_FOR_MS
        && now.saturating_sub(c.nav_at) >= SETTLED_FOR_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10_000_000;

    fn change<'a>(old: &'a str, new: &'a str) -> TitleChange<'a> {
        TitleChange {
            old_url: "https://chat.example/room", new_url: "https://chat.example/room", old_title: old, new_title: new, visible: false,
            loading: false, last_active: NOW - 60_000, nav_at: NOW - 120_000,
        }
    }

    #[test]
    fn an_unread_count_changing_in_a_hidden_settled_tab_is_a_signal() {
        assert!(title_signal(&change("Inbox", "(1) Inbox"), NOW));
        assert!(!title_signal(&change("Inbox", "Inbox"), NOW));
    }

    #[test]
    fn only_an_unread_count_changing_is_count_like() {
        for (a, b) in [
            ("Inbox", "(1) Inbox"),
            ("(2) Chat", "(3) Chat"),
            ("(9) Chat", "(10) Chat"),
            ("Discord | #general", "• Discord | #general"),
            ("Slack | #general", "* Slack | #general"),
            ("카카오톡", "카카오톡 (3)"),
            ("Home / X", "(12) Home / X"),
            ("Inbox (3) - me@example.com", "Inbox (4) - me@example.com"),
        ] {
            assert!(count_like(a, b), "{a:?} -> {b:?}");
        }
        for (a, b) in [
            ("Orders", "Orders - Play Console"),
            ("Loading", "Article"),
            ("Chat", "New message!"),
            ("(1) Live", "(1) Live!"),
            ("Chat", "Chat"),
            ("Inbox (3)", "Outbox (3)"),
        ] {
            assert!(!count_like(a, b), "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn a_title_announcing_news_is_message_like_but_a_site_name_or_a_retitle_is_not() {
        for (a, b) in [
            ("Chat", "New message from Alice"),
            ("Chat", "Alice sent you a message"),
            ("Slack", "새 메시지 1개 - Slack"),
            ("카카오톡", "카카오톡 - 알림 3"),
            ("Inbox", "New mail - Inbox"),
            ("Team", "Alice mentioned you - Team"),
            ("Mail", "Mail - 읽지 않은 메일"),
            ("메일", "새 메일 1통 - 메일"),
            // 이전 제목에 이미 든 낱말이어도 "new"·"새"가 소식의 종류 바로 앞에 붙으면 새 소식이다
            ("Messages", "New message – Messages"),
            ("Chat", "New messages (2) - Chat"),
            ("메시지", "새 메시지 - 메시지"),
            ("알림", "새 알림 1개 - 알림"),
        ] {
            assert!(message_like(a, b), "{a:?} -> {b:?}");
        }
        for (a, b) in [
            ("Orders", "Orders - Play Console"),
            ("Loading", "Article"),
            ("ChatGPT", "ChatGPT - Weekend plans"),
            ("Chat - Alice", "Chat - Bob"),
            ("Shop", "Renew your plan"),
            ("News", "Latest news today"),
            ("City News", "New transit plan approved"),
            ("뉴스", "새 교통 계획 확정"),
            ("Tech", "New iPhone review - Tech"),
            ("Messages", "Messages - Inbox"),
            ("Home", "Home"),
        ] {
            assert!(!message_like(a, b), "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn noisy_title_changes_are_not_signals() {
        // 보이는 탭, 불러오는 중, 이동(주소가 바뀜), 빈 제목
        let mut c = change("a", "b");
        c.visible = true;
        assert!(!title_signal(&c, NOW));
        let mut c = change("a", "b");
        c.loading = true;
        assert!(!title_signal(&c, NOW));
        let mut c = change("a", "b");
        c.new_url = "https://chat.example/other";
        assert!(!title_signal(&c, NOW));
        assert!(!title_signal(&change("", "Loaded"), NOW));
        // 숨기자마자 바꾸는 사이트("돌아오세요!")
        let mut c = change("Shop", "Come back!");
        c.last_active = NOW - 1_000;
        assert!(!title_signal(&c, NOW));
        // 뒤에서 열린 탭이 불러온 직후 늦게 정한 제목
        let mut c = change("Loading", "Article");
        c.nav_at = NOW - 10_000;
        assert!(!title_signal(&c, NOW));
        // http(s)가 아닌 페이지
        let mut c = change("a", "b");
        c.old_url = "chrome://downloads/";
        c.new_url = "chrome://downloads/";
        assert!(!title_signal(&c, NOW));
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tr-liveapp-{tag}-{}", crate::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(FILE)
    }

    #[test]
    fn hosts_survive_a_restart_and_expire_after_the_ttl() {
        let p = temp("persist");
        let v = Vault::default();
        let mut a = LiveApps::open(p.clone(), v.clone(), NOW);
        assert!(a.note("https://Mail.Example.com/u/0", Reason::TitleWhileHidden, NOW));
        assert!(!a.note("https://mail.example.com/other", Reason::TitleWhileHidden, NOW + 1));
        assert!(a.note("https://chat.example/", Reason::Notifications, NOW));
        let b = LiveApps::open(p.clone(), v.clone(), NOW + 1000);
        assert!(b.contains_url("https://mail.example.com/inbox"));
        assert!(!b.contains_url("https://example.com/"), "only the exact host");
        assert_eq!(b.list().iter().find(|(h, _)| h == "chat.example").map(|(_, e)| e.reason), Some(Reason::Notifications));
        assert_eq!(load(&v, &p).len(), 2);
        // 30일 동안 다시 신호가 없으면 잊는다
        let c = LiveApps::open(p.clone(), v, NOW + 1 + TTL_MS);
        assert!(!c.contains_url("https://mail.example.com/"));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn unlock_merges_old_hosts_unless_wiped_and_keeps_new_signals() {
        use std::os::unix::fs::PermissionsExt;
        for (wipe, restart) in [(false, false), (true, false), (true, true)] {
            if restart && !cfg!(target_os = "macos") { continue; }
            let path = temp("late-key");
            let dir = path.parent().unwrap();
            let key = crate::vault::tests::FixedKey([6; crate::vault::KEY_LEN]);
            let old = "https://old.example/";
            let new = "https://new.example/";
            LiveApps::open(path.clone(), Vault::open(&key), NOW).note(old, Reason::Notifications, NOW);
            let vault = Vault::memory_only();
            let mut apps = LiveApps::open(path.clone(), vault.clone(), NOW);
            if wipe {
                let original = std::fs::metadata(dir).unwrap().permissions();
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
                let result = apps.clear_checked();
                std::fs::set_permissions(dir, original).unwrap();
                assert_eq!(result, (0, false));
            }
            let visible_at_start = if restart {
                apps = LiveApps::open(path.clone(), vault.clone(), NOW);
                LiveApps::open(path.clone(), Vault::open(&key), NOW).contains_url(old)
            } else { false };
            assert!(apps.note(new, Reason::TitleWhileHidden, NOW));
            assert!(vault.retry_held(&key));
            apps.merge_from_disk(NOW);
            vault.release_writes();
            apps.flush();
            let restarted = LiveApps::open(path.clone(), vault, NOW);
            let visible = (visible_at_start, restarted.contains_url(old), restarted.contains_url(new));
            let _ = std::fs::remove_dir_all(dir);
            assert_eq!(visible, (false, !wipe, true), "wipe={wipe}, restart={restart}: old on startup, old after unlock, new");
        }
    }

    #[test]
    fn forgetting_a_host_is_saved() {
        let p = temp("forget");
        let mut a = LiveApps::open(p.clone(), Vault::default(), NOW);
        a.note("https://chat.example/", Reason::Notifications, NOW);
        assert!(a.forget("Chat.Example"));
        assert!(!a.forget("chat.example"));
        assert!(!LiveApps::open(p.clone(), Vault::default(), NOW).contains_url("https://chat.example/"));
        assert!(!a.note("about:blank", Reason::Notifications, NOW));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// 디스크의 목록은 암호문이고 0600이다. 옛 평문 목록은 그 자리에서 암호화하고, 키가 없는 실행은 평문을 지운 뒤 아무것도 쓰지 않는다.
    /// `clear`는 파일까지 지운다.
    #[test]
    fn the_host_list_is_encrypted_on_disk() {
        let p = temp("vault");
        let v = Vault::default();
        let mut a = LiveApps::open(p.clone(), v.clone(), NOW);
        a.note("https://zq-mail.example/inbox", Reason::TitleWhileHidden, NOW);
        let raw = std::fs::read(&p).unwrap();
        assert!(raw.starts_with(b"TRV1") && !raw.windows(7).any(|w| w == b"zq-mail"));
        assert_eq!(crate::vault::tests::mode(&p), 0o600);
        assert_eq!(a.clear(), 1);
        assert!(!p.exists() && a.list().is_empty());

        let plain = br#"{"hosts":{"zq-old.example":{"reason":"notifications","since":1,"seen":10000000}}}"#;
        std::fs::write(&p, plain).unwrap();
        assert!(LiveApps::open(p.clone(), v.clone(), NOW).contains_url("https://zq-old.example/"));
        let raw = std::fs::read(&p).unwrap();
        assert!(raw.starts_with(b"TRV1") && !raw.windows(6).any(|w| w == b"zq-old"));

        std::fs::write(&p, plain).unwrap();
        let mut m = LiveApps::open(p.clone(), Vault::memory_only(), NOW);
        assert!(m.contains_url("https://zq-old.example/") && !p.exists(), "plaintext must not stay on disk when there is no key");
        m.note("https://zq-new.example/", Reason::Notifications, NOW);
        assert!(!p.exists());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
