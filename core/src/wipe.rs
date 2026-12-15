//! 탭리플이 남긴 기록 모두 지우기(`Controller::wipe_all`). 크롬의 "인터넷 사용 기록 삭제"는 크롬 프로필만 지우고 이 데이터는 건드리지 않으므로
//! 앱이 메뉴 항목 등에서 따로 부른다. 크롬 프로필(쿠키·방문 기록·확장)은 지우지 않는다.
//!
//! 지우는 것: 탭 복사본(그림·글자·링크·색인, 메모리 전용 실행의 복사본 포함), 보관 목록, 세션 파일, 되살리지 않고 남겨 둔 지난 세션(`session-prev.json`),
//! 에이전트 작업공간 파일(`workspaces.json`), 알아낸 라이브 앱 사이트 목록(`live_apps.json`),
//! 에이전트 기록(`agent.log`, `agent.log.1`), 탭이 스스로 `about:blank`로 바뀐 일의 흔적(`blank-nav.log`, 출처가 적혀 있다)과 예전 판이 남긴 에이전트 스크린샷(`agent-shots/`), 열리지 않아 옮겨 둔 파일(`quarantine/`),
//! 메모리에 쥐어 둔 글꼴(`hybrid::store`).
//! 데이터 폴더에 쓰는 파일 중 지우지 않는 것은 사용자 설정(`prefs.json`, `agent.json`)과 설정 잠금 표지뿐이다.
//! 복사본 폴더에는 최근 복사본, `history.state` 파일, 사이트 아이콘이 함께 들어 있어 복사본과 같이 지워진다. 복사본을 보여 주던 동결 탭은 복사본 없이 제목·주소만 보이는 자리표시 화면으로 바꾼다(열어 보면 되살아난다).
//! 열려 있는 탭 목록은 탭이 열려 있는 동안 세션에 다시 저장된다(다음 실행에 탭을 되살리기 위한 것이라 지금 열린 탭은 남는다).
//!
//! 크롬의 기록 삭제를 CDP로 알아채는 길은 찾지 못했다: 브라우저 수준 CDP에는 방문 기록·인터넷 사용 기록 삭제 이벤트가 없고,
//! `Storage` 도메인 이벤트는 출처마다 따로 구독해야 해 "모두 지웠다"를 믿을 만하게 가르지 못한다. 그래서 앱이 이 함수를 직접 부른다.
use crate::controller::{Controller, FrozenRt, Inner};
use crate::{frozen_url, js, page};
use serde_json::json;
use std::sync::Arc;

/// 지운 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WipeReport {
    /// 지운 복사본 수.
    pub copies: usize,
    /// 지운 보관 항목 수.
    pub archived: usize,
    /// 자리표시 화면으로 바꾼 동결 탭 수.
    pub placeholders: usize,
    /// 잊은 라이브 앱 사이트 수.
    pub live_apps: usize,
    /// 일부 파일을 지우지 못했다. 이때 메모리에서 비운 수를 디스크 삭제 성공으로 표시하지 않는다.
    pub incomplete: bool,
}

/// 처음부터 없었거나 이미 지워진 대상은 다시 지워도 성공이다.
pub(crate) fn removed(result: std::io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// A failed unlink is still reported to the user. Mark only the file that was
/// present at the attempt: the vault replaces files by rename, so a later save
/// at the same path does not inherit the mark. No paths or tab data are stored.
#[cfg(target_os = "macos")]
const WIPE_ATTR: &std::ffi::CStr = c"com.tabripple.wipe-requested";

#[cfg(target_os = "macos")]
pub(crate) fn record_file(path: &std::path::Path) -> Option<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.nlink() == 1).then_some(file)
}

pub(crate) fn remove_record(path: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    let original = record_file(path);
    if removed(std::fs::remove_file(path)) { return true; }
    #[cfg(target_os = "macos")]
    if let Some(file) = original {
        use std::os::fd::AsRawFd;
        // SAFETY: live file descriptor, NUL-terminated name and a one-byte value.
        if unsafe { libc::fsetxattr(file.as_raw_fd(), WIPE_ATTR.as_ptr(), b"1".as_ptr().cast(), 1, 0, 0) } != 0 {
            crate::trace::log("wipe: unable to mark the retained file for the next startup");
        }
    }
    false
}

/// 이 파일 자체에 전체 삭제 요청이 기록돼 있으면 복원 대상에서 제외한다.
/// 삭제 성공 여부는 이 표시가 아니라 `WipeReport`로 확인한다.
pub fn was_wiped(path: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(file) = record_file(path) {
        use std::os::fd::AsRawFd;
        let mut value = [0u8; 1];
        // SAFETY: live file descriptor, NUL-terminated name and a one-byte buffer.
        let n = unsafe { libc::fgetxattr(file.as_raw_fd(), WIPE_ATTR.as_ptr(), value.as_mut_ptr().cast(), value.len(), 0, 0) };
        return n == 1 && value == *b"1";
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    false
}

impl Controller {
    /// 탭리플이 디스크와 메모리에 남긴 기록을 모두 지운다(크롬 프로필은 그대로). 동결 중인 작업이 끝나기를 기다렸다가 지운다.
    pub async fn wipe_all(&self) -> WipeReport {
        self.0.wipe_all().await
    }
}

impl Inner {
    async fn wipe_all(self: &Arc<Self>) -> WipeReport {
        // An outstanding restore must not publish old history or a backup after the wipe.
        // Take the same turn as startup and vault recovery, before acquiring freeze slots.
        let _turn = self.session.restore_turn.lock().await;
        // 지우는 사이에 새 복사본이 생기지 않게 동결과 겹치지 않는다: 동결 자리를 모두 잡는다(진행 중인 동결이 끝나기를 기다린다)
        let _freeze = self.freeze_slots.acquire_many(crate::controller::FREEZE_SLOTS as u32).await;
        let base = self.base().to_string();
        // 복사본을 보여 주는 동결 탭: 제목·주소만 실은 자리표시 주소로 옮길 준비(주소는 메모리와 탭 주소에만 있다)
        let moves: Vec<(String, String)> = {
            let mut st = self.st.lock().unwrap();
            st.interrupted_history.clear();
            let targets: Vec<(String, String, String)> = st
                .frozen
                .iter()
                .filter(|(_, f)| !f.lazy)
                .filter_map(|(id, f)| {
                    let meta = self.store.meta(&f.copy)?;
                    let tab_url = st.tabs.get(id).map(|t| t.url.clone()).unwrap_or_default();
                    Some((id.clone(), self.orig_url_locked(&st, id, &tab_url), meta.title))
                })
                .collect();
            targets
                .into_iter()
                .map(|(id, orig, title)| {
                    let copy = crate::util::new_id();
                    let url = frozen_url::build_lazy(&base, &copy, &orig, &title);
                    st.frozen.insert(id.clone(), FrozenRt { copy, home: None, lazy: true, orig: Some(orig), mem: None, resume: None, seen: None });
                    (id, url)
                })
                .collect()
        };
        let (copies, copies_cleared) = self.store.wipe_checked();
        // 지나간 글꼴을 쥐어 둔 메모리(복사본의 재료)도 버린다
        crate::hybrid::store::FontStore::global().clear();
        self.pending.lock().unwrap().clear();
        self.carried.lock().unwrap().clear();
        let mut placeholders = 0;
        for (id, url) in &moves {
            if let Ok(session) = self.session_of(id) {
                if page::call_top(&self.cdp, &session, id, js::REVIVE, &[json!(url), json!(frozen_url::all_bases(&base))]).await.is_ok_and(|v| v == "ok") {
                    placeholders += 1;
                }
            }
        }
        let (archived, archive_cleared) = self.archive.lock().unwrap().clear_checked();
        let session_cleared = self.session.forget(&self.session_path());
        let (live_apps, sites_cleared) = self.live_apps.lock().unwrap().clear_checked();
        let mut incomplete = !(copies_cleared && archive_cleared && session_cleared && sites_cleared);
        self.st.lock().unwrap().live_tabs.clear();
        self.refresh_live_flags();
        let dir = self.settings().data_dir;
        // 두 세션 파일은 위에서 같은 쓰기 잠금 아래 지웠다.
        incomplete |= !remove_record(&dir.join(crate::session::WORKSPACES_FILE));
        for f in ["agent.log", "agent.log.1"] {
            incomplete |= !removed(std::fs::remove_file(dir.join(f)));
        }
        // 탭 출처가 적힌 `blank-nav.log`: 쓰기·줄이기와 같은 잠금 아래에서 지운다
        incomplete |= !self.navlog.wipe_checked();
        incomplete |= !removed(std::fs::remove_dir_all(dir.join("agent-shots")));
        // 열리지 않아 옮겨 둔 세션·보관 목록·라이브 앱 목록 파일(`archive::quarantine`): 암호문이지만 탭 주소와 제목이 든 기록이다
        incomplete |= !removed(std::fs::remove_dir_all(dir.join(crate::archive::QUARANTINE_DIR)));
        crate::trace::log(format!(
            "wipe: incomplete={incomplete}, {copies} copies, {archived} archive entries, {live_apps} live app sites, {placeholders} frozen tabs turned into placeholders"
        ));
        WipeReport { copies, archived, placeholders, live_apps, incomplete }
    }
}
