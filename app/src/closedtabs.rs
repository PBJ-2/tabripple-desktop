//! 크로미움의 닫은 탭 목록 파일(`Default/Sessions/Tabs_*`)에서 "사용자가 닫은 것"과 "앱을 끝내며 닫힌 것"을 가른다.
//!
//! 왜: 앱은 끝내면서 브라우저(탭)를 하나씩 닫는다(`Handler::close_all_browsers`). 크로미움은 이 탭들을 닫은 탭 목록에 적고, 그 파일이 다음 실행에 남아
//! 닫은 탭 다시 열기(⌘⇧T)가 방금 세션으로 저장한 탭들을 하나씩 겹쳐 열었다. 그렇다고 깨끗이 끝난 뒤 목록 파일을 통째로 지우면
//! 지난 실행에서 사용자가 닫은 창·탭도 함께 사라진다(창 A를 닫고 B를 둔 채 끝내면 크롬은 다시 켠 뒤에도 A를 다시 열 수 있다).
//!
//! 그래서 닫기를 시작하기 직전의 목록 파일을 따로 복사해 두고(`save_baseline`), 다음 실행이 깨끗이 끝난 뒤였다면 크로미움을 켜기 전에
//! 그 복사본으로 되돌린다(`settle_at_clean_start`). 끝내며 닫힌 항목은 복사 뒤에 생기므로 빠지고, 그 전에 사용자가 닫은 항목은 남는다.
//! 크로미움은 목록을 저장 지연(약 2.5초) 뒤에야 파일에 쓰므로, 사용자가 방금 닫은 것이 파일에 닿을 때까지 기다린 뒤 복사한다(`settle_wait_ms`).
//! 복사본이 없으면(컨트롤러 없이 끝낸 앱 등) 예전처럼 목록 파일을 모두 지운다. 충돌로 끝난 뒤에는 어느 쪽도 하지 않는다(`exitmark.rs`).
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// 복사본을 두는 폴더 이름(데이터 폴더 `tabripple/` 안).
const BASELINE: &str = "closed-at-quit";
/// 복사하는 중인 폴더. 다 복사한 뒤 `BASELINE`으로 바꿔 이름을 붙이므로 `BASELINE`이 있으면 완전한 복사본이다.
const BASELINE_TMP: &str = "closed-at-quit.tmp";
/// 사용자가 탭·창을 닫은 뒤 크로미움이 닫은 탭 목록을 파일에 쓰기까지 기다리는 시간(밀리초). 크로미움의 저장 지연(2.5초)에 여유를 더했다.
pub const FLUSH_MS: u64 = 3000;

/// 사용자가 마지막으로 탭·창을 닫은 때(앱이 끝내는 중이 아닐 때 브라우저가 없어진 때).
static LAST_USER_CLOSE: Mutex<Option<Instant>> = Mutex::new(None);

/// 사용자가 탭이나 창을 닫았다(끝내는 중이 아닐 때 브라우저가 없어졌다).
pub fn user_closed() {
    *LAST_USER_CLOSE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// 사용자가 닫은 것이 크로미움의 목록 파일에 닿을 때까지 더 기다려야 하는 시간(밀리초). 기다릴 것이 없으면 0.
pub fn settle_wait_ms() -> u64 {
    let last = *LAST_USER_CLOSE.lock().unwrap_or_else(|e| e.into_inner());
    wait_after(last.map(|t| t.elapsed().as_millis() as u64))
}

/// 사용자가 마지막으로 닫은 지 `since_ms`가 지났을 때 더 기다릴 시간.
fn wait_after(since_ms: Option<u64>) -> u64 {
    since_ms.map_or(0, |s| FLUSH_MS.saturating_sub(s))
}

fn lists_dir(profile: &Path) -> PathBuf {
    profile.join("Default").join("Sessions")
}

fn is_list_file(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with("Tabs_")
}

fn baseline_dir(profile: &Path) -> PathBuf {
    profile.join("tabripple").join(BASELINE)
}

/// 크로미움이 남긴 닫은 탭 목록 파일을 모두 지운다. 지운 개수.
fn remove_lists(profile: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(lists_dir(profile)) else { return 0 };
    dir.flatten().filter(|e| is_list_file(&e.file_name())).filter(|e| std::fs::remove_file(e.path()).is_ok()).count()
}

/// 지금의 닫은 탭 목록 파일을 복사본 폴더에 복사한다(앱이 브라우저를 닫기 시작하기 직전에 부른다). 복사한 파일 개수.
/// 파일이 하나도 없어도 빈 복사본을 만든다("사용자가 닫은 것이 없다"는 뜻이다). 복사하다 실패하면 복사본을 남기지 않는다(다음 실행이 예전처럼 모두 지운다).
pub fn save_baseline(profile: &Path) -> std::io::Result<usize> {
    let tmp = profile.join("tabripple").join(BASELINE_TMP);
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_dir_all(baseline_dir(profile));
    std::fs::create_dir_all(&tmp)?;
    let mut copied = 0;
    let result = (|| {
        if let Ok(dir) = std::fs::read_dir(lists_dir(profile)) {
            for e in dir.flatten().filter(|e| is_list_file(&e.file_name())) {
                std::fs::copy(e.path(), tmp.join(e.file_name()))?;
                copied += 1;
            }
        }
        std::fs::rename(&tmp, baseline_dir(profile))
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    result.map(|()| copied)
}

/// 복사본을 버린다(끝내기가 취소됐다: 그 뒤의 다른 끝내기가 오래된 복사본으로 목록을 되돌리면 안 된다).
pub fn discard_baseline(profile: &Path) {
    let _ = std::fs::remove_dir_all(baseline_dir(profile));
    let _ = std::fs::remove_dir_all(profile.join("tabripple").join(BASELINE_TMP));
}

/// 시작할 때 지난 실행이 깨끗이 끝났다: 목록 파일을 끝내기 직전의 복사본으로 되돌리고 복사본을 지운다. (되돌린 파일 수, 지운 파일 수).
/// 복사본이 없으면 목록 파일을 모두 지운다(예전 동작). 크로미움을 켜기 전에 부른다.
pub fn settle_at_clean_start(profile: &Path) -> (usize, usize) {
    let base = baseline_dir(profile);
    let Ok(saved) = std::fs::read_dir(&base) else {
        discard_baseline(profile);
        return (0, remove_lists(profile));
    };
    let saved: Vec<_> = saved.flatten().filter(|e| is_list_file(&e.file_name())).collect();
    let dropped = remove_lists(profile);
    let _ = std::fs::create_dir_all(lists_dir(profile));
    let restored = saved.iter().filter(|e| std::fs::copy(e.path(), lists_dir(profile).join(e.file_name())).is_ok()).count();
    discard_baseline(profile);
    (restored, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tr-closedtabs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(profile: &Path, name: &str, bytes: &[u8]) {
        std::fs::create_dir_all(lists_dir(profile)).unwrap();
        std::fs::write(lists_dir(profile).join(name), bytes).unwrap();
    }

    fn names(profile: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(lists_dir(profile)).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn the_wait_covers_the_flush_delay_after_the_last_user_close() {
        assert_eq!(wait_after(None), 0, "nothing was ever closed by the user");
        assert_eq!(wait_after(Some(0)), FLUSH_MS);
        assert_eq!(wait_after(Some(1200)), FLUSH_MS - 1200);
        assert_eq!(wait_after(Some(FLUSH_MS)), 0);
        assert_eq!(wait_after(Some(60_000)), 0);
    }

    /// 사용자가 닫은 항목(복사본에 있는 것)은 깨끗한 시작 뒤에도 남고, 끝내며 닫힌 항목(복사한 뒤에 생긴 것)은 사라진다.
    #[test]
    fn what_the_user_closed_survives_a_clean_start_and_what_the_quit_closed_does_not() {
        let p = temp("survive");
        put(&p, "Tabs_100", b"closed-by-user");
        assert_eq!(save_baseline(&p).unwrap(), 1);
        // 끝내며 닫힌 탭이 같은 파일에 덧붙고, 크로미움이 새 파일도 만든다
        put(&p, "Tabs_100", b"closed-by-user+closed-by-quit");
        put(&p, "Tabs_200", b"closed-by-quit");
        put(&p, "Session_300", b"not-a-closed-tab-list");
        assert_eq!(settle_at_clean_start(&p), (1, 2));
        assert_eq!(names(&p), ["Session_300", "Tabs_100"]);
        assert_eq!(std::fs::read(lists_dir(&p).join("Tabs_100")).unwrap(), b"closed-by-user");
        assert!(!baseline_dir(&p).exists(), "the copy is used once");
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 사용자가 닫은 것이 없었으면 복사본이 비어 있고, 끝내며 닫힌 항목은 모두 지워진다.
    #[test]
    fn an_empty_copy_means_nothing_was_closed_by_the_user() {
        let p = temp("empty");
        assert_eq!(save_baseline(&p).unwrap(), 0);
        put(&p, "Tabs_1", b"quit");
        assert_eq!(settle_at_clean_start(&p), (0, 1));
        assert!(names(&p).is_empty());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn without_a_copy_the_lists_are_dropped_as_before() {
        let p = temp("nocopy");
        put(&p, "Tabs_1", b"x");
        put(&p, "Tabs_2", b"x");
        assert_eq!(settle_at_clean_start(&p), (0, 2));
        assert!(names(&p).is_empty());
        // 프로필 폴더가 아직 없어도 괜찮다
        assert_eq!(settle_at_clean_start(&temp("missing").join("none")), (0, 0));
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 취소된 끝내기의 복사본은 버려진다: 오래된 복사본이 다음 끝내기에서 사용자가 그 뒤에 닫은 것을 지우면 안 된다.
    #[test]
    fn a_discarded_copy_is_not_used() {
        let p = temp("discard");
        put(&p, "Tabs_1", b"old");
        save_baseline(&p).unwrap();
        discard_baseline(&p);
        put(&p, "Tabs_1", b"old+closed-later-by-user");
        // 복사본이 없으니 예전 동작(모두 지움). 오래된 복사본으로 되돌리지 않는다
        assert_eq!(settle_at_clean_start(&p), (0, 1));
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 복사하지 못하면 실패로 알린다(끝내기가 실행 표지를 남겨, 다음 실행이 복사본 없는 깨끗한 시작으로 보고 목록을 모두 지우지 않게 한다). 목록은 그대로다.
    #[test]
    fn a_failed_copy_is_reported_and_leaves_the_lists_alone() {
        let p = temp("fail");
        put(&p, "Tabs_1", b"closed-by-user");
        // 데이터 폴더 자리에 파일이 있어 복사본 폴더를 만들 수 없다
        std::fs::write(p.join("tabripple"), b"").unwrap();
        assert!(save_baseline(&p).is_err());
        assert!(!baseline_dir(&p).exists());
        assert_eq!(std::fs::read(lists_dir(&p).join("Tabs_1")).unwrap(), b"closed-by-user");
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 새로 복사하면 이전 복사본을 덮는다.
    #[test]
    fn a_new_copy_replaces_the_old_one() {
        let p = temp("replace");
        put(&p, "Tabs_1", b"first");
        save_baseline(&p).unwrap();
        put(&p, "Tabs_1", b"second");
        save_baseline(&p).unwrap();
        put(&p, "Tabs_1", b"second+quit");
        settle_at_clean_start(&p);
        assert_eq!(std::fs::read(lists_dir(&p).join("Tabs_1")).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&p);
    }
}
