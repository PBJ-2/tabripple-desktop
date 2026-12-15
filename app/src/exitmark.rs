//! 지난 실행이 깨끗이 끝났는지 안다: 시작할 때 실행 표지 파일(`tabripple/running`)을 만들고, 정상으로 끝나면 지운다.
//! 시작할 때 표지가 이미 있으면 지난 실행은 충돌·강제 종료·전원 끊김으로 끝난 것이다(크롬이 프로필 설정의 `exit_type`으로 아는 것을 앱이 스스로 안다:
//! 앱의 끝내기는 크롬의 종료 순서를 그대로 따르지 않아 그 값을 믿을 수 없다).
//!
//! 깨끗이 끝난 뒤에는 크로미움이 남긴 닫은 탭 목록 파일(`Default/Sessions/Tabs_*`)에서 앱이 끝내며 닫은 탭을 걷어 낸다. 앱은 끝내면서 탭을 하나씩 닫으므로
//! (`Handler::close_all_browsers`) 그 파일에는 방금 세션으로 저장한 탭들이 "닫은 탭"으로 들어 있고, 다음 실행에서 닫은 탭 다시 열기(⌘⇧T)가
//! 그것들을 한 번에 하나씩 겹쳐 열었다. 걷어 내는 방법은 `closedtabs.rs`: 닫기 직전에 복사해 둔 목록으로 되돌려 사용자가 그 전에 닫은 창·탭은 남긴다.
//! 충돌로 끝난 뒤에는 목록을 건드리지 않는다: 그 실행에서 사용자가 닫은 탭이 그대로 남아 있다.
//!
//! 어떻게 끝났든 크로미움의 지난 세션 파일(`Default/Sessions/Session_*`)은 시작할 때 지운다(`drop_chromium_session`): 세션을 되살리는 것은 앱(`session.json`)뿐이어야 한다.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 표지 파일의 이름(데이터 폴더 `tabripple/` 안).
const MARKER: &str = "running";

static UNCLEAN: AtomicBool = AtomicBool::new(false);
/// 이 실행이 표지를 만들었다(같은 프로필을 쓰는 다른 앱이 이미 떠 있어 건드리지 않았다면 거짓).
static WROTE: AtomicBool = AtomicBool::new(false);

fn marker(profile: &Path) -> PathBuf {
    profile.join("tabripple").join(MARKER)
}

/// 이 프로필을 쓰는 다른 앱이 지금 떠 있는가. 크로미움은 프로필 폴더에 `SingletonLock` 심볼릭 링크("호스트-프로세스번호")를 두고,
/// 죽은 프로세스의 링크는 남는다. 떠 있는 앱이 있으면 이 실행은 곧 CEF가 그쪽에 넘기고 끝나므로 그 앱의 표지를 건드리면 안 된다.
pub(crate) fn another_instance_running(profile: &Path) -> bool {
    let Ok(target) = std::fs::read_link(profile.join("SingletonLock")) else { return false };
    let Some(pid) = target.to_string_lossy().rsplit('-').next().and_then(|p| p.parse::<i32>().ok()) else { return false };
    if pid <= 0 || pid as u32 == std::process::id() {
        return false;
    }
    // SAFETY: 신호 0은 프로세스가 있는지만 묻는다.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

/// `begin_at`이 한 일: (지난 실행이 깨끗이 끝나지 않았다, 이번 실행의 표지를 썼다, 지운 닫은 탭 목록 개수, 끝내기 직전 목록으로 되돌린 개수, 지운 크로미움 세션 파일 개수).
#[derive(Debug, PartialEq, Eq)]
struct Begun {
    unclean: bool,
    wrote: bool,
    purged: usize,
    restored: usize,
    sessions: usize,
}

/// 크로미움이 지난 실행의 창·탭을 스스로 되살리지 못하게 그 세션 파일(`Default/Sessions/Session_*`)을 `tabripple/chromium-session-prev/`로 치운다. 치운 개수.
/// 세션은 앱이 `session.json`으로 한 번만 되살린다. 크로미움은 시작 설정이 "이어서 열기"(앱이 늘 이렇게 둔다)이면 지난 세션 파일을 읽어 창을 직접 되살리는데,
/// 강제 종료·SIGTERM·충돌·전원 끊김 뒤에는 그 파일에 지난 창이 그대로 남아 있어서 앱의 복원과 겹쳐 창이 둘 넘게 보이고 탭이 갈라졌다.
/// 지우지 않고 옮기는 이유: 그 실행이 키체인이 잠겨 세션을 쓰지 못했다면 이 파일이 탭의 유일한 기록이다. 그 경우는 아예 치우지 않는다(`note_session_unsaved`):
/// 앱 쪽 사본이 없을 때는 크로미움의 복원이 겹침보다 낫다. 치워 둔 것은 가장 최근 하나뿐이다(치울 것이 있을 때만 이전 것을 비운다).
/// 치우는 것은 시작 때뿐이고(이 실행의 세션 파일은 아직 없다), 닫은 탭 목록(`Tabs_*`, ⌘⇧T)은 건드리지 않는다.
fn drop_chromium_session(profile: &Path, unclean: bool) -> usize {
    let unsaved = profile.join("tabripple").join(UNSAVED);
    if unsaved.exists() {
        // 표지는 한 번만 쓴다: 이번 실행이 키가 없으면 컨트롤러가 다시 적는다
        let _ = std::fs::remove_file(&unsaved);
        return 0;
    }
    // A crash before the first successful save (or after an incomplete wipe) can also predate the keychain warning.
    if unclean && !has_restorable_session(profile) {
        return 0;
    }
    let Ok(dir) = std::fs::read_dir(profile.join("Default").join("Sessions")) else { return 0 };
    let files: Vec<PathBuf> = dir.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("Session_")).map(|e| e.path()).collect();
    if files.is_empty() {
        return 0;
    }
    let aside = profile.join("tabripple").join("chromium-session-prev");
    let _ = std::fs::remove_dir_all(&aside);
    if std::fs::create_dir_all(&aside).is_err() {
        // 옮길 곳이 없으면 되살려지게 둔다: 지우는 것보다 겹치는 것이 낫다
        return 0;
    }
    files.iter().filter(|f| f.file_name().is_some_and(|n| std::fs::rename(f, aside.join(n)).is_ok())).count()
}

/// 세션을 디스크에 쓰지 못하는 실행(키체인이 잠겨 키가 없다)의 표지 파일(데이터 폴더 `tabripple/` 안).
const UNSAVED: &str = "session-unsaved";

/// 이 실행은 세션을 디스크에 쓰지 못한다(키가 없다): 충돌하면 크로미움의 세션 파일이 이 실행의 탭을 가진 유일한 기록이다. 시작할 때 컨트롤러가 키 없음을 안 뒤에 부른다.
pub fn note_session_unsaved(profile: &Path) {
    let path = profile.join("tabripple").join(UNSAVED);
    if path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) {
        let _ = std::fs::write(path, b"");
    }
}

/// 키를 늦게 받아 세션을 쓸 수 있게 됐다: 크로미움의 세션 파일은 더는 유일한 기록이 아니다.
pub fn note_session_saved(profile: &Path) {
    let _ = std::fs::remove_file(profile.join("tabripple").join(UNSAVED));
}

/// 같은 프로필을 쓰는 다른 앱이 떠 있으면 아무것도 하지 않는다(None).
fn begin_at(profile: &Path) -> Option<Begun> {
    if another_instance_running(profile) {
        return None;
    }
    let path = marker(profile);
    let unclean = path.exists();
    let (restored, purged) = if unclean {
        crate::closedtabs::discard_baseline(profile);
        (0, 0)
    } else {
        crate::closedtabs::settle_at_clean_start(profile)
    };
    let sessions = drop_chromium_session(profile, unclean);
    let wrote = path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&path, std::process::id().to_string()).is_ok();
    Some(Begun { unclean, wrote, purged, restored, sessions })
}

/// 시작할 때 CEF를 켜기 전에 한 번 부른다. 지난 실행이 깨끗이 끝나지 않았는지 기록하고, 이번 실행의 표지를 만든다.
pub fn begin(profile: &Path) {
    let Some(b) = begin_at(profile) else {
        tabripple_core::trace::log("exit marker: another instance is running on this profile, leaving the marker alone");
        return;
    };
    UNCLEAN.store(b.unclean, Ordering::SeqCst);
    WROTE.store(b.wrote, Ordering::SeqCst);
    let _ = PROFILE.set(profile.to_path_buf());
    tabripple_core::trace::log(format!(
        "exit marker: the previous run {} (marker written {}, {} closed-tab lists dropped, {} put back as they were before the quit, {} chromium session files dropped)",
        if b.unclean { "ended abnormally" } else { "ended cleanly" },
        b.wrote,
        b.purged,
        b.restored,
        b.sessions
    ));
}

/// 복원할 앱 세션 파일이 남아 있는가. 전체 삭제에 실패해 표시만 남긴 파일은 제외한다.
pub(crate) fn has_restorable_session(profile: &Path) -> bool {
    let path = profile.join("tabripple").join(tabripple_core::session::FILE);
    path.is_file() && !tabripple_core::wipe::was_wiped(&path)
}

/// 이 실행이 쓰는 프로필 폴더(`begin`이 표지를 맡은 실행에서만 있다).
pub fn profile() -> Option<&'static Path> {
    PROFILE.get().map(|p| p.as_path())
}

/// 지난 실행이 충돌·강제 종료로 끝났다(`begin`이 표지를 이미 보았다).
pub fn previous_exit_unclean() -> bool {
    UNCLEAN.load(Ordering::SeqCst)
}

/// `begin`이 받은 프로필 폴더(끝내기 감시 스레드가 `_exit` 직전에 인자 없이 `end_registered`를 부른다).
static PROFILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// 정상으로 끝난다: 표지를 지운다. 메시지 루프가 끝나고 CEF를 내린 뒤에 부른다.
pub fn end(profile: &Path) {
    if WROTE.swap(false, Ordering::SeqCst) {
        let _ = std::fs::remove_file(marker(profile));
        tabripple_core::trace::log("exit marker: removed (clean exit)");
    }
}

/// 끝내기 감시 스레드(`quit::before_hard_exit`)가 사용자의 끝내기를 `_exit`로 마무리하기 직전에 부른다. 감시 스레드는 마지막 세션 저장이 끝난 뒤에만 부른다
/// (`quit::reaper_step`): 세션이 이미 저장됐으므로 정상 종료로 친다. 이 표지를 지우지 않으면 멈춘 끝내기를 강제로 끝낸 다음 실행이 충돌로 끝난 것처럼 복원 안내를 띄운다.
/// 저장이 끝나지 않은 채 끝나는 경우는 부르지 않으므로 표지가 남아 다음 실행이 비정상 종료로 안다.
pub fn end_registered() {
    if let Some(profile) = PROFILE.get() {
        end(profile);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tr-exitmark-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn seed_tab_lists(profile: &Path) {
        std::fs::create_dir_all(profile.join("tabripple")).unwrap();
        std::fs::write(profile.join("tabripple").join(tabripple_core::session::FILE), b"saved").unwrap();
        let s = profile.join("Default/Sessions");
        std::fs::create_dir_all(&s).unwrap();
        std::fs::write(s.join("Tabs_1"), b"x").unwrap();
        std::fs::write(s.join("Tabs_2"), b"x").unwrap();
        std::fs::write(s.join("Session_1"), b"x").unwrap();
    }

    #[test]
    fn a_clean_exit_drops_the_closed_tab_lists_when_no_copy_was_taken() {
        // 깨끗이 끝난 뒤(표지 없음), 끝내기 직전 복사본이 없다: 닫은 탭 목록은 지우고 크로미움의 지난 세션 파일도 지운다(앱이 세션을 되살린다)
        let p = temp("clean");
        seed_tab_lists(&p);
        assert_eq!(begin_at(&p), Some(Begun { unclean: false, wrote: true, purged: 2, restored: 0, sessions: 1 }));
        assert!(!p.join("Default/Sessions/Session_1").exists() && !p.join("Default/Sessions/Tabs_1").exists());
        // 프로필 폴더가 아직 없어도 괜찮다
        assert_eq!(begin_at(&temp("none").join("missing")), Some(Begun { unclean: false, wrote: true, purged: 0, restored: 0, sessions: 0 }));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn a_clean_exit_keeps_what_the_user_closed_before_the_quit() {
        // 끝내기 직전의 목록(사용자가 닫은 창 A)이 복사돼 있고, 끝내며 닫힌 탭이 목록에 덧붙었다: 시작할 때 복사한 목록으로 돌아간다
        let p = temp("keep");
        seed_tab_lists(&p);
        std::fs::write(p.join("Default/Sessions/Tabs_1"), b"window A").unwrap();
        crate::closedtabs::save_baseline(&p).unwrap();
        std::fs::write(p.join("Default/Sessions/Tabs_1"), b"window A + tabs closed by the quit").unwrap();
        assert_eq!(begin_at(&p), Some(Begun { unclean: false, wrote: true, purged: 2, restored: 2, sessions: 1 }));
        assert_eq!(std::fs::read(p.join("Default/Sessions/Tabs_1")).unwrap(), b"window A");
        // 충돌로 끝난 실행의 복사본은 쓰지 않고 지운다
        crate::closedtabs::save_baseline(&p).unwrap();
        std::fs::write(p.join("Default/Sessions/Tabs_1"), b"window A + closed after the copy").unwrap();
        assert_eq!(begin_at(&p), Some(Begun { unclean: true, wrote: true, purged: 0, restored: 0, sessions: 0 }));
        assert_eq!(std::fs::read(p.join("Default/Sessions/Tabs_1")).unwrap(), b"window A + closed after the copy");
        assert!(!p.join("tabripple/closed-at-quit").exists());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn the_chromium_session_is_moved_aside_never_destroyed() {
        // 지난 실행이 키체인이 잠긴 채(저장 못 함) 아니었던 경우: 크로미움 세션은 되살려지지 않게 치우되 지우지 않는다. 가장 최근 것 하나만 남는다
        let p = temp("aside");
        seed_tab_lists(&p);
        std::fs::write(p.join("Default/Sessions/Session_1"), b"first").unwrap();
        assert_eq!(begin_at(&p).map(|b| b.sessions), Some(1));
        assert!(!p.join("Default/Sessions/Session_1").exists());
        assert_eq!(std::fs::read(p.join("tabripple/chromium-session-prev/Session_1")).unwrap(), b"first", "the session must be kept, not deleted");
        std::fs::write(p.join("Default/Sessions/Session_2"), b"second").unwrap();
        begin_at(&p);
        assert!(p.join("tabripple/chromium-session-prev/Session_2").exists());
        assert!(!p.join("tabripple/chromium-session-prev/Session_1").exists(), "only the latest set stays");
        // 치울 것이 없는 실행은 남겨 둔 것을 건드리지 않는다
        begin_at(&p);
        assert!(p.join("tabripple/chromium-session-prev/Session_2").exists());
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn a_crash_before_the_first_save_keeps_chromium_recovery() {
        let p = temp("early-crash");
        seed_tab_lists(&p);
        std::fs::remove_file(p.join("tabripple").join(tabripple_core::session::FILE)).unwrap();
        std::fs::write(marker(&p), b"crashed").unwrap();
        assert_eq!(begin_at(&p).map(|b| b.sessions), Some(0));
        assert!(crate::restore::has_chromium_session(&p));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_wipe_marked_session_keeps_chromium_recovery_and_skips_restore_hold() {
        let p = temp("wiped-session");
        seed_tab_lists(&p);
        let session = p.join("tabripple").join(tabripple_core::session::FILE);
        assert!(has_restorable_session(&p));
        let path_c = std::ffi::CString::new(session.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::setxattr(path_c.as_ptr(), c"com.tabripple.wipe-requested".as_ptr(), b"1".as_ptr().cast(), 1, 0, 0) };
        assert_eq!(rc, 0);
        assert!(!has_restorable_session(&p));
        std::fs::write(marker(&p), b"crashed").unwrap();
        assert_eq!(begin_at(&p).map(|b| b.sessions), Some(0));
        assert!(crate::restore::has_chromium_session(&p));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn a_run_that_could_not_save_its_session_leaves_the_chromium_session_for_chromium() {
        // 지난 실행이 키체인이 잠겨 세션을 쓰지 못했다(표지 `session-unsaved`): 크로미움 세션이 그 탭들의 유일한 기록이므로 그대로 두어 크로미움이 되살리게 한다
        let p = temp("unsaved");
        seed_tab_lists(&p);
        note_session_unsaved(&p);
        assert_eq!(begin_at(&p).map(|b| b.sessions), Some(0));
        assert!(p.join("Default/Sessions/Session_1").exists(), "the only record of those tabs must stay where chromium reads it");
        assert!(!p.join("tabripple/session-unsaved").exists(), "the flag is consumed: this run decides again");
        // 다음 실행은 평소대로 치운다
        assert_eq!(begin_at(&p).map(|b| b.sessions), Some(1));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn a_marker_left_behind_means_the_previous_run_did_not_finish() {
        let p = temp("marker");
        seed_tab_lists(&p);
        // 첫 실행: 표지가 없었으니 지난 실행은 깨끗했다. 닫은 탭 목록은 지워지고 표지가 생긴다
        assert_eq!(begin_at(&p), Some(Begun { unclean: false, wrote: true, purged: 2, restored: 0, sessions: 1 }));
        assert!(marker(&p).exists());
        // 끝내지 못한 채(충돌) 다시 시작: 지난 실행은 비정상이고, 이번에 생긴 닫은 탭 목록은 지우지 않는다. 크로미움의 지난 세션 파일은 이때도 지운다(앱이 되살린다)
        seed_tab_lists(&p);
        assert_eq!(begin_at(&p), Some(Begun { unclean: true, wrote: true, purged: 0, restored: 0, sessions: 1 }));
        assert!(p.join("Default/Sessions/Tabs_1").exists(), "the closed tabs of a crashed run must stay");
        assert!(!p.join("Default/Sessions/Session_1").exists(), "chromium must not find the crashed run's windows to restore on its own");
        // 깨끗이 끝나(표지를 지움) 다시 시작: 깨끗하다
        std::fs::remove_file(marker(&p)).unwrap();
        assert_eq!(begin_at(&p), Some(Begun { unclean: false, wrote: true, purged: 2, restored: 0, sessions: 0 }));
        let _ = std::fs::remove_dir_all(&p);
    }

    /// 끝내기 감시 스레드의 `_exit` 직전 호출(`end_registered`)이 `begin`이 쓴 표지를 지운다. 두 번 불러도 괜찮다.
    #[test]
    fn the_hard_exit_hook_clears_the_marker_begin_wrote() {
        let p = temp("hook");
        begin(&p);
        assert!(marker(&p).exists());
        end_registered();
        assert!(!marker(&p).exists(), "a forced exit after a stalled quit must not look like a crash");
        end_registered();
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn only_a_live_process_in_the_singleton_lock_counts_as_another_instance() {
        let p = temp("lock");
        assert!(!another_instance_running(&p), "no lock");
        // 죽은 프로세스(충돌 뒤에 남은 링크): 다른 앱이 아니다
        std::os::unix::fs::symlink("host-2147483000", p.join("SingletonLock")).unwrap();
        assert!(!another_instance_running(&p), "a stale lock must not stop the marker logic");
        let _ = std::fs::remove_file(p.join("SingletonLock"));
        // 살아 있는 다른 프로세스(부모 프로세스)
        let parent = unsafe { libc::getppid() };
        std::os::unix::fs::symlink(format!("host-{parent}"), p.join("SingletonLock")).unwrap();
        assert!(another_instance_running(&p), "a live process in the lock is another instance");
        // 내 프로세스는 다른 앱이 아니다
        let _ = std::fs::remove_file(p.join("SingletonLock"));
        std::os::unix::fs::symlink(format!("host-{}", std::process::id()), p.join("SingletonLock")).unwrap();
        assert!(!another_instance_running(&p));
        let _ = std::fs::remove_dir_all(&p);
    }
}
