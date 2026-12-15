//! 보관 목록: 자동 보관(탭 수 상한)으로 닫은 탭의 주소·제목·아이콘·시각과 뒤로/앞으로 가기 기록을 디스크에 남기고 검색한다. 파일은 `vault`로 암호화한다.
//! 항목은 사용자가 다시 열거나(`take`) 데이터를 지울 때(`clear`)까지 남는다: 시간이 지나도 사라지지 않는다. 개수가 상한을 넘을 때만 가장 오래된 것부터 빠지고, 그때는 기록을 남긴다.
use crate::error::Result;
use crate::vault::{Loaded, Vault};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const LABEL: &str = "archive";
const DELETIONS_LABEL: &str = "archive-user-deleted";

// If the directory cannot accept a new journal, keep the explicit deletion IDs
// on the retained archive itself. A normal atomic replacement drops this copy.
#[cfg(target_os = "macos")]
mod retained_wipe {
    use super::*;
    use std::collections::HashSet;
    use std::os::fd::AsRawFd;

    const ATTR: &std::ffi::CStr = c"com.tabripple.archive-pending-wipe";
    const LABEL: &str = "archive-pending-wipe";
    const MAX_BYTES: usize = 4 * 1024 * 1024;

    pub(super) fn save(a: &Archive) -> Option<()> {
        let file = crate::wipe::record_file(&a.path)?;
        let data = a.vault.seal(LABEL, &serde_json::to_vec(&a.user_deleted).ok()?)?;
        if data.len() > MAX_BYTES { return None; }
        // SAFETY: the descriptor and the entire encrypted buffer live through this call.
        let result = unsafe { libc::fsetxattr(file.as_raw_fd(), ATTR.as_ptr(), data.as_ptr().cast(), data.len(), 0, 0) };
        (result == 0).then_some(())
    }

    /// What the retained file's pending-wipe attribute says.
    pub(super) enum PendingAttr {
        None,
        Opened(HashSet<String>),
        /// Not readable yet (no key, transient I/O error): keep waiting and never replace the file.
        Locked,
        /// Can never be opened although a persistent key is present (the key was reset, or the value is damaged).
        Corrupt,
    }

    pub(super) fn read(a: &Archive) -> PendingAttr {
        let Some(file) = crate::wipe::record_file(&a.path) else { return PendingAttr::None };
        let fd = file.as_raw_fd();
        // Without a key the value cannot be judged; with one, a failed decryption is permanent.
        let broken = || if a.vault.persistent() { PendingAttr::Corrupt } else { PendingAttr::Locked };
        // SAFETY: the zero-length query uses no buffer and the descriptor is live.
        let size = unsafe { libc::fgetxattr(fd, ATTR.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
        if size < 0 {
            return match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ENOATTR | libc::ENOTSUP) => PendingAttr::None,
                _ => PendingAttr::Locked,
            };
        }
        if size == 0 || size as usize > MAX_BYTES { return broken(); }
        let mut data = vec![0u8; size as usize];
        // SAFETY: the descriptor is live and the allocated buffer has the supplied length.
        let n = unsafe { libc::fgetxattr(fd, ATTR.as_ptr(), data.as_mut_ptr().cast(), data.len(), 0, 0) };
        if n != size { return PendingAttr::Locked; }
        match a.vault.unseal(LABEL, &data) {
            Loaded::Opened(bytes) => serde_json::from_slice(&bytes).map(PendingAttr::Opened).unwrap_or_else(|_| broken()),
            Loaded::Locked | Loaded::Missing => PendingAttr::Locked,
            Loaded::Corrupt | Loaded::Legacy(_) => broken(),
        }
    }
}

/// 보관 항목 수의 상한. 넘으면 가장 오래된 항목부터 빠진다(기록을 남긴다).
pub const MAX_ENTRIES: usize = 50_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub id: String,
    pub url: String,
    pub title: String,
    pub favicon: String,
    /// 보관한 시각(유닉스 ms).
    pub archived_at: u64,
    /// 양식 전송(POST)의 결과였다: 주소를 GET으로 다시 열면 결과가 아니라 다른 화면(또는 오류)이 나오고 저절로 다시 전송해서도 안 되므로,
    /// 다시 열 때 저장한 복사본(`copy`)을 보여 준다(없어졌으면 눌러야 여는 자리표시 화면). 옛 판의 항목에는 없다.
    #[serde(default)]
    pub post: bool,
    /// 이 항목을 다시 열 때 보여 줄 복사본(POST 결과만). 보관 목록에 있는 동안 최근 복사본 정리가 지우지 않는다(`Archive::kept_copies`).
    #[serde(default)]
    pub copy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<crate::session::SavedNav>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub index: usize,
}

fn is_zero(index: &usize) -> bool {
    *index == 0
}

pub struct Archive {
    path: PathBuf,
    vault: Vault,
    /// 최근에 보관한 것이 앞.
    entries: Vec<Entry>,
    /// 항목 수 상한(제품은 `MAX_ENTRIES`, 시험은 줄인다).
    max_entries: usize,
    /// 다시 여는 중인 항목 id(`begin_reopen`~`end_reopen`): 목록 화면·검색에서는 빠지지만 파일에는 남는다. 새 탭이 생긴 뒤에야 지운다:
    /// 예전에는 항목을 먼저 지우고 저장한 뒤 탭을 열어, 탭을 열지 못했거나 그 사이 앱이 끝나면 항목도 탭도 없어졌다.
    reopening: std::collections::HashSet<String>,
    /// 다시 열어 탭이 생겼는데 파일에서 아직 지우지 못한 항목 id(파일을 다시 쓰지 못했다): 목록 화면·검색에서는 빠지고, 다음에 파일을 쓸 때
    /// (다른 보관·다시 열기, 앱을 끝낼 때 `retry_removals`) 함께 빠진다. 메모리에서만 지우면 다음 실행이 옛 파일의 항목을 다시 보여 두 번째 탭을 열게 된다.
    removed: std::collections::HashSet<String>,
    /// Explicit removals awaiting sync acknowledgement; capacity trimming never adds ids here.
    user_deleted: std::collections::HashSet<String>,
    sync_enabled: bool,
    // A file which could not be read is not an empty archive. Retry before any replacement.
    pending_read: bool,
    // A failed explicit wipe invalidates the old rows, not the sync journal.
    discard_prior: bool,
}

/// 열리지 않는 암호 파일을 지우지 않고 같은 폴더의 `quarantine/` 아래로 옮겨 둔다(`<이름>.<유닉스 ms>`). 옮긴 자리를 돌려준다.
/// 암호문이라 그대로 두어도 새지 않고, 키를 되찾거나 원인을 알면 사람이 열어 볼 수 있다. 앱은 이 파일을 다시 쓰지 않는다.
/// `replacement`가 있으면 원본 대신 이 바이트(다시 암호화한 것)를 넣고 원본은 지운다: 평문이었던 파일을 평문으로 남기지 않는다.
/// 옮기지 못하면 이유를 기록하고 원본을 그대로 둔다(None).
pub fn quarantine(path: &Path, label: &str, why: &str, replacement: Option<&[u8]>) -> Option<PathBuf> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).join(QUARANTINE_DIR);
    let name = path.file_name()?.to_string_lossy().into_owned();
    let result = (|| -> std::io::Result<PathBuf> {
        crate::vault::private_dir(&dir)?;
        let mut dest = dir.join(format!("{name}.{}", crate::util::now_ms()));
        if dest.exists() {
            dest = dir.join(format!("{name}.{}-{}", crate::util::now_ms(), crate::util::new_id()));
        }
        match replacement {
            Some(bytes) => {
                crate::vault::write_private(&dest, bytes)?;
                std::fs::remove_file(path)?;
            }
            None => std::fs::rename(path, &dest)?,
        }
        Ok(dest)
    })();
    match result {
        Ok(dest) => {
            crate::trace::log(format!("{label}: {why}; moved to {QUARANTINE_DIR}/ and not used"));
            Some(dest)
        }
        Err(e) => {
            crate::trace::log(format!("{label}: {why}; could not move it to {QUARANTINE_DIR}/ ({}); left in place", e.kind()));
            None
        }
    }
}

/// 격리 폴더 이름(데이터 폴더 안).
pub const QUARANTINE_DIR: &str = "quarantine";

/// 금고로 쓴 JSON 파일을 읽는다(세션·보관 목록 공용).
/// - 암호화 이전 판의 평문: 읽은 뒤 키가 있으면 암호화해 그 자리에 다시 쓰고, 키가 없으면 지운다(평문을 디스크에 남기지 않는다).
///   읽히지 않는 평문은 키가 있으면 암호화해 격리 폴더에 둔다.
/// - 열리지 않는 암호 파일(진짜로 깨졌다, 다른 키): 지우지 않고 `quarantine/`로 옮기고 없는 것으로 본다(사용하지 않는다).
/// - 파일 시스템이 읽기를 거부한 파일(권한, 입출력 오류): 깨진 것이 아니다. 몇 번 다시 시도한 뒤에도 안 되면 그 자리에 그대로 두고 없는 것으로 본다.
/// - 키가 없는 실행에서 만난 암호 파일: 그대로 두고 없는 것으로 본다(다음에 키가 있는 실행이 연다).
pub(crate) fn load_json<T: serde::de::DeserializeOwned>(vault: &Vault, path: &Path, label: &str) -> Option<T> {
    let loaded = match vault.read_io(path, label) {
        Ok(l) => l,
        Err(e) => {
            crate::trace::log(format!("{label}: file could not be read ({}); left in place", e.kind()));
            return None;
        }
    };
    match loaded {
        Loaded::Opened(b) => {
            let v = serde_json::from_slice(&b).ok();
            if v.is_none() {
                quarantine(path, label, "decrypted file is not valid", None);
            }
            v
        }
        Loaded::Legacy(b) => {
            let v: Option<T> = serde_json::from_slice(&b).ok();
            // 키를 막 받아 쓰기가 막혀 있다(`Vault::retry_held`): 암호화해 쓸 수 없으니 평문을 지우지 말고 둔다(쓰기가 열린 뒤 다시 읽을 때 옮긴다)
            if v.is_some() && vault.writes_held() {
                return v;
            }
            let migrated = v.is_some() && vault.write(path, label, &b).unwrap_or(false);
            if migrated {
                crate::trace::log(format!("{label}: plaintext file from an older version encrypted in place"));
            } else if v.is_none() && vault.persistent() {
                // 읽히지 않는 평문: 암호화해 격리 폴더에 두고 원본은 지운다
                let sealed = vault.seal(label, &b);
                if sealed.is_none() || quarantine(path, label, "plaintext file from an older version is not valid", sealed.as_deref()).is_none() {
                    let _ = std::fs::remove_file(path);
                    crate::trace::log(format!("{label}: plaintext file from an older version removed"));
                }
            } else {
                let _ = std::fs::remove_file(path);
                crate::trace::log(format!("{label}: plaintext file from an older version removed"));
            }
            v
        }
        Loaded::Corrupt => {
            quarantine(path, label, "file could not be decrypted", None);
            None
        }
        Loaded::Missing | Loaded::Locked => None,
    }
}

/// 보관 항목을 다시 열 주소. 양식 전송(POST)의 결과였던 http(s) 항목은 원래 주소를 열지 않는다(GET으로 열면 결과가 아니고, 저절로 다시 전송해서도 안 된다):
/// 복사본이 남아 있으면(`copy_exists`) 그 동결 주소, 없으면 눌러야 여는 자리표시 주소(`placeholder_id`는 새 id). 그 밖의 항목은 원래 주소다(`session::open_url`과 같은 규칙).
pub fn reopen_url(base: &str, e: &Entry, copy_exists: bool, placeholder_id: &str) -> String {
    if !e.post || !crate::util::is_http(&e.url) {
        return e.url.clone();
    }
    match &e.copy {
        Some(copy) if copy_exists => crate::frozen_url::build_post(base, copy, &e.url, &e.title),
        _ => crate::frozen_url::build_lazy_post(base, placeholder_id, &e.url, &e.title),
    }
}

/// 보관 목록 파일을 풀어 읽는다(시험 구동기처럼 앱 밖에서 같은 키로 볼 때). 열리지 않으면 빈 목록.
pub fn load(vault: &Vault, path: &Path) -> Vec<Entry> {
    load_json(vault, path, LABEL).unwrap_or_default()
}

impl Archive {
    pub fn open(path: PathBuf, vault: Vault) -> Archive {
        // 본문을 지우지 못해도 별도 동기화 삭제 기록은 read_pending에서 계속 읽는다.
        let discard_prior = crate::wipe::was_wiped(&path);
        let mut archive = Archive { path, vault, entries: vec![], user_deleted: Default::default(), pending_read: true, discard_prior,
            sync_enabled: false, max_entries: MAX_ENTRIES, reopening: Default::default(), removed: Default::default() };
        archive.read_pending();
        archive
    }

    /// The app enables recording only for a signed-in device with archive sync on.
    pub fn set_sync_enabled(&mut self, enabled: bool) {
        self.sync_enabled = enabled;
    }

    /// 키를 늦게 받았다(`Vault::retry`): 그동안 메모리에만 있던 항목을 디스크의 옛 목록에 합쳐 쓴다. 옛 목록을 덮어쓰지 않는다.
    pub fn merge_from_disk(&mut self) {
        self.pending_read = true;
        if self.read_pending() { let _ = self.save(); }
    }

    fn read_pending(&mut self) -> bool {
        if !self.pending_read { return true }
        // Read both independently. A wipe may have saved only its ids while the main
        // journal was unavailable. Neither read failure should orphan receipt copies.
        let mut missing_deletions = false;
        for extension in ["user-deleted", "pending-wipe"] {
            let path = self.path.with_extension(extension);
            let deleted: Option<std::collections::HashSet<String>> = load_json(&self.vault, &path, DELETIONS_LABEL);
            missing_deletions |= deleted.is_none() && path.try_exists().unwrap_or(true);
            self.user_deleted.extend(deleted.unwrap_or_default());
        }
        #[cfg(target_os = "macos")]
        match retained_wipe::read(self) {
            retained_wipe::PendingAttr::Opened(ids) => {
                self.user_deleted.extend(ids);
                self.discard_prior = true;
            }
            retained_wipe::PendingAttr::None => {}
            retained_wipe::PendingAttr::Locked => return false, // Never replace the last journal before the key arrives.
            retained_wipe::PendingAttr::Corrupt => {
                // The key was reset, so this journal can never be opened. Waiting would refuse every new row forever.
                // The failed wipe still stands: the old rows stay discarded and the next write replaces the file (and this attribute).
                crate::trace::log("archive: the pending wipe journal could not be decrypted; its deletion ids are lost, the old rows stay discarded");
                self.discard_prior = true;
            }
        }
        if self.discard_prior {
            // Collect retained row ids before any unlock flush or retry can replace/unlink the old file.
            if self.sync_enabled && !self.collect_retained_ids() { return false }
            self.pending_read = missing_deletions;
            return !self.pending_read;
        }
        let disk: Option<Vec<Entry>> = load_json(&self.vault, &self.path, LABEL);
        if disk.is_none() && self.path.try_exists().unwrap_or(true) { return false }
        let merging = !self.entries.is_empty();
        let disk = disk.unwrap_or_default();
        // A crash between committing the deletion journal and rewriting the archive
        // leaves stale rows on disk. They too must be removed before acknowledging.
        self.removed.extend(disk.iter().filter(|e| self.user_deleted.contains(&e.id)).map(|e| e.id.clone()));
        self.entries.extend(disk);
        let mut seen = std::collections::HashSet::new();
        // Reopened entries still on disk retain their copy until write_entries commits.
        self.entries.retain(|e| (self.removed.contains(&e.id) || !self.user_deleted.contains(&e.id)) && seen.insert(e.id.clone()));
        if merging { self.entries.sort_by_key(|e| std::cmp::Reverse(e.archived_at)); }
        self.trim();
        self.pending_read = missing_deletions;
        !self.pending_read
    }

    /// 지금 목록을 파일에 쓴다. 쓰기가 막혀 있어(`Vault::retry_held`) 합친 목록을 못 썼다면 쓰기가 열린 뒤 부른다.
    pub fn flush(&mut self) {
        let _ = self.save();
    }

    /// 다시 열어 탭이 생겼는데 파일에서 지우지 못한 항목이 있으면 파일을 다시 써 본다(앱을 끝낼 때). 남은 것이 없으면 true.
    pub fn retry_removals(&mut self) -> bool {
        if self.removed.is_empty() {
            return true;
        }
        if let Err(e) = self.save() {
            crate::trace::log(format!("archive: the reopened entries still could not be removed from the file: {e}"));
        }
        self.removed.is_empty()
    }

    /// 다시 여는 중인 항목이 있다(보관함 화면이 끝날 때까지 잠깐씩 다시 그린다: 열지 못하면 그 줄이 다시 보인다).
    pub fn is_reopening(&self) -> bool {
        !self.reopening.is_empty()
    }

    /// 맨 앞에 더한다. 항목 수가 상한을 넘으면 가장 오래된 것부터 빠지고 그 수를 기록한다.
    pub fn add(&mut self, e: Entry) -> Result<()> {
        self.entries.insert(0, e);
        let dropped = self.trim();
        if dropped > 0 {
            crate::trace::log(format!("archive: reached the cap of {} entries; dropped the {dropped} oldest", self.max_entries));
        }
        self.save()
    }

    /// Auto-close needs a durable row. A skipped/failed write must not publish a
    /// duplicate on the next sweep or evict an older entry at the capacity limit.
    pub(crate) fn add_durable(&mut self, entry: Entry) -> Result<bool> {
        if !self.read_pending() { return Ok(false) }
        self.entries.insert(0, entry);
        let overflow = self.entries.split_off(self.max_entries.min(self.entries.len()));
        let result = self.write_entries();
        if !matches!(result, Ok(true)) {
            self.entries.extend(overflow);
            self.entries.remove(0);
        } else if !overflow.is_empty() {
            crate::trace::log(format!("archive: reached the cap of {} entries; dropped the {} oldest", self.max_entries, overflow.len()));
        }
        result
    }

    /// 상한을 넘은 가장 오래된 항목을 버리고 그 수를 돌려준다.
    fn trim(&mut self) -> usize {
        let over = self.entries.len().saturating_sub(self.max_entries);
        self.entries.truncate(self.max_entries);
        over
    }

    /// Clear all entries (`Controller::wipe_all`), keeping deletion ids only while archive sync is on. Returns the entry count.
    pub fn clear(&mut self) -> usize {
        self.clear_checked().0
    }

    pub(crate) fn clear_checked(&mut self) -> (usize, bool) {
        // Explicit wipe is not an automatic replacement. A locked vault must not
        // bring the local archive back after unlock. Preserve an unread sync journal.
        let readable = self.read_pending();
        let n = self.entries.len();
        if self.sync_enabled {
            self.user_deleted.extend(self.entries.iter().map(|e| e.id.clone()));
        } else {
            self.user_deleted.clear();
        }
        self.entries.clear();
        self.reopening.clear();
        self.removed.clear();
        // A retry after a failed wipe: the retained file's rows were never recorded as deletions if it could not be read then.
        // Unlinking it before its ids are known would lose them for sync, so keep it until it can be read.
        if self.sync_enabled && self.discard_prior && !self.collect_retained_ids() {
            return (n, false);
        }
        #[cfg(target_os = "macos")]
        if self.sync_enabled && !readable && matches!(retained_wipe::read(self), retained_wipe::PendingAttr::Locked) {
            // A second wipe while locked must not unlink the only copy of the first journal.
            self.discard_prior = true;
            return (n, false);
        }
        // Never replace an unread journal. If we could read the entries, persist their
        // deletion ids separately before unlinking them, even across an immediate restart.
        let saved = if !readable && self.sync_enabled {
            let pending = self.path.with_extension("pending-wipe");
            let prior: Option<std::collections::HashSet<String>> = load_json(&self.vault, &pending, DELETIONS_LABEL);
            if prior.is_none() && pending.try_exists().unwrap_or(true) {
                Ok(false)
            } else {
                self.user_deleted.extend(prior.unwrap_or_default());
                self.write_deletions(&pending)
            }
        } else {
            self.save_user_deletions()
        };
        #[cfg(target_os = "macos")]
        if !matches!(saved, Ok(true)) && self.sync_enabled && !self.user_deleted.is_empty()
            && !self.vault.writes_held() && retained_wipe::save(self).is_none()
        {
            crate::trace::log("archive: could not attach the pending deletion IDs to the retained file");
        }
        let cleared = match saved {
            Ok(true) => crate::wipe::remove_record(&self.path),
            Ok(false) => {
                crate::trace::log("archive: cleared entries could not be saved: vault writes are unavailable");
                false
            }
            Err(e) => {
                crate::trace::log(format!("archive: cleared entries could not be saved: {e}"));
                false
            }
        };
        self.discard_prior = !cleared;
        (n, cleared)
    }

    /// The retained `archive.json` of a failed wipe still holds rows the user deleted: add their ids to the sync deletions (the rows themselves stay discarded).
    /// False while the file exists but cannot be read, so the caller must not unlink or replace it yet.
    fn collect_retained_ids(&mut self) -> bool {
        match load_json::<Vec<Entry>>(&self.vault, &self.path, LABEL) {
            Some(disk) => {
                self.user_deleted.extend(disk.into_iter().map(|e| e.id));
                true
            }
            None => !self.path.try_exists().unwrap_or(true),
        }
    }

    pub fn user_deleted(&self) -> &std::collections::HashSet<String> {
        &self.user_deleted
    }

    pub fn acknowledge_user_deletions(&mut self, ids: &std::collections::HashSet<String>) -> Result<()> {
        if ids.is_empty() || !self.read_pending() || !ids.iter().any(|id| self.user_deleted.contains(id)) { return Ok(()) }
        // Sync acknowledgement must not erase the last evidence of a local removal.
        if (self.discard_prior || !self.removed.is_disjoint(ids)) && !self.write_entries()? { return Ok(()) }
        let prior = self.user_deleted.clone();
        self.user_deleted.retain(|id| !ids.contains(id));
        let result = self.save_user_deletions();
        if !matches!(result, Ok(true)) { self.user_deleted = prior; }
        result.map(|_| ())
    }

    /// Explicit user deletion or restoration, unlike sync projection and archive rollback.
    pub fn take_by_user(&mut self, id: &str) -> Result<Option<Entry>> {
        if self.sync_enabled && self.entries.iter().any(|e| e.id == id) {
            self.user_deleted.insert(id.to_owned());
        }
        self.take(id)
    }

    /// 목록에서 빼고 돌려준다(복원할 때).
    pub fn take(&mut self, id: &str) -> Result<Option<Entry>> {
        let Some(i) = self.entries.iter().position(|e| e.id == id) else { return Ok(None) };
        let e = self.entries.remove(i);
        self.reopening.remove(id);
        self.save()?;
        Ok(Some(e))
    }

    /// 다시 열기를 시작한다: 항목을 목록 화면·검색에서 감추고 돌려준다. 파일에서는 지우지 않는다(`end_reopen`이 새 탭이 생긴 뒤에 지운다).
    /// 없거나 이미 다시 여는 중이면 None(두 번 눌러도 탭이 둘 생기지 않는다).
    pub fn begin_reopen(&mut self, id: &str) -> Option<Entry> {
        let e = self.entries.iter().find(|e| e.id == id && !self.removed.contains(&e.id))?.clone();
        self.reopening.insert(id.to_string()).then_some(e)
    }

    /// 다시 열기가 끝났다. 새 탭이 생겼으면(`opened`) 항목을 지우고 파일을 쓴다: 쓰지 못하면 지울 항목으로 남겨(`removed`) 목록에 보이지 않게 하고
    /// 다음에 파일을 쓸 때 함께 지운다. 못 열었으면 항목을 다시 목록에 보인다(파일에는 그대로 있다).
    pub fn end_reopen(&mut self, id: &str, opened: bool) -> Result<()> {
        if !self.reopening.remove(id) || !opened {
            return Ok(());
        }
        if self.sync_enabled {
            self.user_deleted.insert(id.to_string());
        }
        if self.entries.iter().any(|e| e.id == id) {
            self.removed.insert(id.to_string());
        }
        self.save()
    }

    pub fn all(&self) -> &[Entry] {
        &self.entries
    }

    /// 보관 항목이 다시 열 때 보여 주려고 쥐고 있는 복사본들(최근 복사본 정리가 나이·크기로 지우지 않는다).
    pub fn kept_copies(&self) -> std::collections::HashSet<String> {
        self.entries.iter().filter_map(|e| e.copy.clone()).collect()
    }

    /// 공백으로 나눈 낱말이 주소·제목에 모두 들어 있는 항목(대소문자 무시). 빈 검색어는 전체.
    pub fn search(&self, query: &str) -> Vec<Entry> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.entries
            .iter()
            // 다시 여는 중인 항목은 목록 화면에서 빠진다(새 탭이 생기면 지운다)
            .filter(|e| !self.reopening.contains(&e.id) && !self.removed.contains(&e.id))
            .filter(|e| {
                let hay = format!("{} {}", e.title, e.url).to_lowercase();
                terms.iter().all(|t| hay.contains(t))
            })
            .cloned()
            .collect()
    }

    /// 키가 없는 실행이면 쓰지 않는다(목록은 이번 실행 동안 메모리에만 있다).
    /// 지울 항목(`removed`)은 빼고 쓴다. 디스크에 실제로 쓰고 나서야 그 항목을 메모리에서도 지운다: 쓰지 못하면(오류, 키가 없다, 쓰기가 막혔다)
    /// 다음에 쓸 때 다시 빼 본다(키를 늦게 받아 디스크의 옛 목록을 합쳐도 그 항목은 빠진다).
    fn save(&mut self) -> Result<()> {
        self.write_entries().map(|_| ())
    }

    fn write_entries(&mut self) -> Result<bool> {
        if !self.read_pending() { return Ok(false) }
        if (self.sync_enabled || !self.user_deleted.is_empty()) && !self.save_user_deletions()? {
            return Ok(false);
        }
        let keep: Vec<&Entry> = self.entries.iter().filter(|e| !self.removed.contains(&e.id)).collect();
        let bytes = serde_json::to_vec(&keep)?;
        let wrote = self.vault.write(&self.path, LABEL, &bytes)?;
        if wrote { self.discard_prior = false; }
        if wrote && !self.removed.is_empty() {
            let removed = std::mem::take(&mut self.removed);
            self.entries.retain(|e| !removed.contains(&e.id));
        }
        Ok(wrote)
    }

    fn save_user_deletions(&self) -> Result<bool> {
        if !self.write_deletions(&self.path.with_extension("user-deleted"))? { return Ok(false) }
        match std::fs::remove_file(self.path.with_extension("pending-wipe")) {
            Ok(()) => {},
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(e) => return Err(e.into()),
        }
        Ok(true)
    }

    fn write_deletions(&self, path: &Path) -> Result<bool> {
        if !self.user_deleted.is_empty() {
            return Ok(self.vault.write(path, DELETIONS_LABEL, &serde_json::to_vec(&self.user_deleted)?)?);
        }
        match std::fs::remove_file(path) {
            Ok(()) => {},
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            Err(e) => return Err(e.into()),
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, url: &str, title: &str) -> Entry {
        Entry { id: id.into(), url: url.into(), title: title.into(), favicon: String::new(), archived_at: crate::util::now_ms(), post: false, copy: None, history: Vec::new(), index: 0 }
    }

    /// POST 결과를 다시 열 때는 원래 주소를 열지 않는다: 복사본이 있으면 그 복사본, 없으면 눌러야 여는 자리표시. 일반 항목은 원래 주소다.
    #[test]
    fn a_form_result_reopens_its_copy_or_a_held_placeholder_never_the_plain_address() {
        const B: &str = "http://tabripple.invalid/f/";
        let mut e = entry("e", "https://shop.example/pay?o=1", "paid");
        assert_eq!(reopen_url(B, &e, true, "ph"), "https://shop.example/pay?o=1");
        e.post = true;
        e.copy = Some("c1".into());
        let with_copy = reopen_url(B, &e, true, "ph");
        assert_eq!(with_copy, crate::frozen_url::build_post(B, "c1", "https://shop.example/pay?o=1", "paid"));
        // 복사본 주소에도 POST 표시가 있어, 그 사이 복사본이 없어져도 원래 주소를 GET으로 열지 않는다(`FrozenSite::respond`)
        let cp = crate::frozen_url::parse(B, &with_copy).unwrap();
        assert!(!cp.lazy && cp.post && cp.id == "c1" && cp.orig.as_deref() == Some("https://shop.example/pay?o=1"), "{with_copy}");
        let held = reopen_url(B, &e, false, "ph");
        let p = crate::frozen_url::parse(B, &held).unwrap();
        assert!(p.lazy && p.post && p.id == "ph" && p.orig.as_deref() == Some("https://shop.example/pay?o=1"), "{held}");
        e.copy = None;
        assert_eq!(reopen_url(B, &e, true, "ph"), held, "a form result with no copy id is held too");
    }

    /// 옛 판이 쓴 보관 파일(`post`·`copy` 없음)도 열리고, POST 결과의 복사본 id는 보관 목록이 쥐고 있는 복사본으로 나온다.
    #[test]
    fn old_entries_without_post_fields_load_and_kept_copies_are_listed() {
        let old: Entry = serde_json::from_str(r#"{"id":"o","url":"https://o.example/","title":"o","favicon":"","archived_at":1}"#).unwrap();
        assert!(!old.post && old.copy.is_none());
        let path = std::env::temp_dir().join(format!("trcore-archive-post-{}.json", crate::util::new_id()));
        let mut a = Archive::open(path.clone(), Vault::default());
        a.add(old).unwrap();
        let mut p = entry("p", "https://shop.example/pay", "paid");
        p.post = true;
        p.copy = Some("copy-1".into());
        a.add(p.clone()).unwrap();
        assert_eq!(a.kept_copies().into_iter().collect::<Vec<_>>(), vec!["copy-1".to_string()]);
        assert_eq!(a.take("p").unwrap(), Some(p));
        assert!(a.kept_copies().is_empty(), "restoring an entry releases its copy");
        let _ = std::fs::remove_file(path);
    }

    /// Entries never expire; sync deletions use an encrypted sidecar and wipe preserves their write ordering.
    #[test]
    fn entries_never_expire_and_clear_keeps_only_user_deletion_ids() {
        let path = std::env::temp_dir().join(format!("trcore-archive-{}.json", crate::util::new_id()));
        let mut a = Archive::open(path.clone(), Vault::default());
        a.add(entry("new", "https://new.example/", "new")).unwrap();
        // 5년 전 항목과 1970년의 항목도 그대로다
        let mut old = entry("old", "https://old.example/", "old");
        old.archived_at = crate::util::now_ms() - 5 * 365 * 24 * 60 * 60 * 1000;
        let mut ancient = entry("ancient", "https://ancient.example/", "ancient");
        ancient.archived_at = 0;
        a.entries.push(old);
        a.entries.push(ancient);
        a.save().unwrap();
        assert_eq!(a.search("").len(), 3);
        assert_eq!(a.search("ancient").len(), 1);
        let b = Archive::open(path.clone(), Vault::default());
        assert_eq!(b.all().len(), 3, "nothing is dropped when the file is opened");
        let mut c = Archive::open(path.clone(), Vault::default());
        c.add(entry("x", "https://x.example/", "x")).unwrap();
        assert_eq!(c.all().len(), 4, "adding does not drop old entries");
        assert_eq!(Archive::open(path.clone(), Vault::default()).all().len(), 4);
        let deletions = path.with_extension("user-deleted");
        c.set_sync_enabled(true);
        c.take_by_user("x").unwrap();
        let Loaded::Opened(bytes) = c.vault.read(&path, LABEL) else { panic!("archive not encrypted") };
        assert_eq!(serde_json::from_slice::<Vec<Entry>>(&bytes).unwrap().len(), 3, "older builds still read an array while deletion ids are pending");
        assert!(std::fs::read(&deletions).unwrap().starts_with(b"TRV1"));
        std::fs::remove_file(&deletions).unwrap();
        std::fs::create_dir(&deletions).unwrap();
        assert_eq!(c.clear(), 3);
        assert_eq!(load(&Vault::default(), &path).len(), 3, "the archive survives when deletion ids cannot be committed");
        std::fs::remove_dir(&deletions).unwrap();
        c.clear();
        assert!(c.all().is_empty() && !path.exists());
        let mut c = Archive::open(path.clone(), Vault::default());
        assert_eq!(c.user_deleted().len(), 4, "the wipe ids survive restart in the sidecar");
        c.acknowledge_user_deletions(&c.user_deleted().clone()).unwrap();
        assert!(!path.exists() && !deletions.exists(), "acknowledgement removes the sidecar without recreating the archive");

        // Signed out or archive sync off: neither removal path records ids.
        c.add(entry("delete-off", "https://off.example/", "off")).unwrap();
        c.take_by_user("delete-off").unwrap();
        c.add(entry("restore-off", "https://off.example/", "off")).unwrap();
        assert!(c.begin_reopen("restore-off").is_some());
        c.end_reopen("restore-off", true).unwrap();
        assert!(c.user_deleted().is_empty() && !deletions.exists());
        c.add(entry("wipe-off", "https://off.example/", "off")).unwrap();
        assert_eq!(c.clear(), 1);
        assert!(!path.exists() && !deletions.exists());

        c.set_sync_enabled(true);
        c.add(entry("pending", "https://pending.example/", "pending")).unwrap();
        c.take_by_user("pending").unwrap();
        assert!(deletions.exists());
        c.set_sync_enabled(false);
        c.clear();
        assert!(c.user_deleted().is_empty() && !path.exists() && !deletions.exists(), "signed-out wipe removes pending ids too");
    }

    /// 상한을 넘을 때만 가장 오래된 것부터 빠지고, 몇 개가 빠졌는지 기록에 남는다. 제품 상한은 넉넉하다.
    #[test]
    fn the_cap_drops_the_oldest_and_says_so() {
        assert!(MAX_ENTRIES >= 50_000);
        let path = std::env::temp_dir().join(format!("trcore-archive-cap-{}.json", crate::util::new_id()));
        let mut a = Archive::open(path.clone(), Vault::default());
        a.max_entries = 3;
        for i in 0..3 {
            a.add(entry(&format!("e{i}"), &format!("https://e{i}.example/"), &format!("e{i}"))).unwrap();
        }
        assert_eq!(a.all().len(), 3);
        // 하나 더하면 가장 오래된 하나가 빠진다. 빠진 수는 `trim`이 알려 주고 `add`가 기록에 남긴다
        a.entries.insert(0, entry("e3", "https://e3.example/", "e3"));
        assert_eq!(a.trim(), 1);
        a.entries.insert(0, entry("e4", "https://e4.example/", "e4"));
        assert_eq!(a.trim(), 1);
        let ids: Vec<&str> = a.all().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["e4", "e3", "e2"], "the newest stay; the two oldest were evicted");
        assert_eq!(a.trim(), 0, "nothing to drop under the cap");
        a.add(entry("e5", "https://e5.example/", "e5")).unwrap();
        assert_eq!(Archive::open(path.clone(), Vault::default()).all().len(), 3);
        let _ = std::fs::remove_file(path);
    }

    fn quarantined(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join(QUARANTINE_DIR)).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }

    /// 진짜로 깨진 파일(잘림, 바이트가 바뀜, 다른 키)은 지우지 않고 격리 폴더로 옮긴다. 그 목록은 쓰지 않고, 이후 저장은 새 파일을 만든다.
    #[test]
    fn a_corrupt_archive_is_quarantined_not_deleted() {
        let dir = crate::vault::tests::temp_dir("archive-quarantine");
        let path = dir.join("archive.json");
        let key_a = Vault::with_key(&[1; 32]);
        let key_b = Vault::with_key(&[2; 32]);
        let mut a = Archive::open(path.clone(), key_a.clone());
        a.add(entry("1", "https://secret-marker.example/", "비밀 탭")).unwrap();
        let good = std::fs::read(&path).unwrap();
        // 1) 다른 키로는 열리지 않는다: 격리하고 빈 목록으로 시작한다
        let wrong = Archive::open(path.clone(), key_b.clone());
        assert!(wrong.all().is_empty());
        assert!(!path.exists(), "the unreadable file is no longer in the way");
        let q = quarantined(&dir);
        assert_eq!(q.len(), 1);
        assert_eq!(std::fs::read(&q[0]).unwrap(), good, "the ciphertext is kept byte for byte");
        assert!(q[0].file_name().unwrap().to_string_lossy().starts_with("archive.json."), "{q:?}");
        assert_eq!(crate::vault::tests::mode(&dir.join(QUARANTINE_DIR)), 0o700);
        // 키가 돌아오면 사람이 되돌릴 수 있다: 격리 파일은 원래 키로 그대로 열린다
        assert_eq!(key_a.read(&q[0], LABEL), Loaded::Opened(serde_json::to_vec(&vec![entry_eq(&a)]).unwrap()));
        // 2) 잘린 파일, 3) 한 바이트가 바뀐 파일도 같다. 앞의 격리 파일은 그대로 남는다
        std::fs::write(&path, &good[..good.len() - 5]).unwrap();
        assert!(Archive::open(path.clone(), key_a.clone()).all().is_empty());
        let mut flipped = good.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        std::fs::write(&path, &flipped).unwrap();
        assert!(Archive::open(path.clone(), key_a.clone()).all().is_empty());
        assert_eq!(quarantined(&dir).len(), 3, "each unreadable file was kept");
        // 이후의 저장은 새 목록을 만든다
        let mut fresh_list = Archive::open(path.clone(), key_a.clone());
        fresh_list.add(entry("2", "https://b.example/", "b")).unwrap();
        assert_eq!(Archive::open(path.clone(), key_a).all().len(), 1);
        assert_eq!(quarantined(&dir).len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn entry_eq(a: &Archive) -> Entry {
        a.all()[0].clone()
    }

    /// 읽지 못한 파일은 깨진 것이 아니다: `Vault::read`는 `Locked`, `read_io`는 오류로 돌려주고 파일은 그대로 있다. 없는 파일만 `Missing`이다.
    #[test]
    fn an_unreadable_file_is_left_alone_not_called_corrupt() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::vault::tests::temp_dir("archive-unreadable");
        let v = Vault::with_key(&[5; 32]);
        let f = dir.join("archive.json");
        v.write(&f, LABEL, b"[1]").unwrap();
        assert_eq!(v.read(&f, LABEL), Loaded::Opened(b"[1]".to_vec()));
        // 파일 자리에 폴더가 있다(읽기 오류, 없음이 아니다)
        let d = dir.join("is-a-dir");
        std::fs::create_dir(&d).unwrap();
        assert_eq!(v.read(&d, LABEL), Loaded::Locked);
        assert!(v.read_io(&d, LABEL).is_err());
        assert_eq!(v.read(&dir.join("none"), LABEL), Loaded::Missing);
        // 읽기 권한이 없는 파일(관리자로 돌 때는 읽혀서 이 확인을 건너뛴다): 격리하지 않고 그 자리에 둔다
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&f).is_err() {
            assert_eq!(v.read(&f, LABEL), Loaded::Locked, "permission errors are not corruption");
            let got: Option<Vec<Entry>> = load_json(&v, &f, LABEL);
            assert!(got.is_none() && quarantined(&dir).is_empty() && f.exists(), "a permission error must not move or delete the file");
        }
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(v.read(&f, LABEL), Loaded::Opened(b"[1]".to_vec()), "the file was never touched");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_locked_archive_can_be_wiped_and_an_unread_journal_does_not_orphan_receipts() {
        let dir = crate::vault::tests::temp_dir("archive-journal-retry");
        let path = dir.join("archive.json");
        let vault = Vault::with_key(&[7; 32]);
        let mut receipt = entry("old", "https://old.example/", "old");
        receipt.post = true;
        receipt.copy = Some("receipt".into());
        Archive::open(path.clone(), vault.clone()).add(receipt).unwrap();
        let journal = path.with_extension("user-deleted");
        std::fs::create_dir(&journal).unwrap();
        let mut archive = Archive::open(path.clone(), vault.clone());
        assert!(archive.kept_copies().contains("receipt"));
        assert!(!archive.add_durable(entry("new", "https://new.example/", "new")).unwrap());
        std::fs::remove_dir(journal).unwrap();
        let mut locked = Archive::open(path.clone(), Vault::open(&crate::vault::Unavailable("denied")));
        locked.clear();
        assert!(!path.exists() && Archive::open(path, vault).all().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_journal_protects_reopened_receipts_and_wipe_ids_across_restart() {
        let dir = crate::vault::tests::temp_dir("archive-pending-deletions");
        let path = dir.join("archive.json");
        let vault = Vault::with_key(&[8; 32]);
        let mut receipt = entry("old", "https://old.example/", "old");
        receipt.post = true;
        receipt.copy = Some("receipt".into());
        let mut first = Archive::open(path.clone(), vault.clone());
        first.add(receipt).unwrap();
        first.add(entry("wipe", "https://wipe.example/", "wipe")).unwrap();
        let journal = path.with_extension("user-deleted");
        std::fs::create_dir(&journal).unwrap();
        let mut archive = Archive::open(path.clone(), vault.clone());
        archive.set_sync_enabled(true);
        archive.begin_reopen("old").unwrap();
        archive.end_reopen("old", true).unwrap();
        assert!(archive.kept_copies().contains("receipt"));
        archive.clear();
        assert!(!path.exists());
        drop(archive);
        std::fs::remove_dir(&journal).unwrap();
        assert!(vault.write(&journal, DELETIONS_LABEL, br#"["prior"]"#).unwrap());
        let mut restarted = Archive::open(path.clone(), vault.clone());
        assert_eq!(restarted.user_deleted(), &["old".into(), "wipe".into(), "prior".into()].into());
        restarted.acknowledge_user_deletions(&restarted.user_deleted().clone()).unwrap();
        assert!(Archive::open(path, vault).user_deleted().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn restart_after_failed_archive_unlink_preserves_only_new_entries_and_existing_deletions() {
        use std::os::unix::fs::PermissionsExt;
        for sync in [false, true] {
            let dir = crate::vault::tests::temp_dir("archive-wipe-restart");
            let path = dir.join("archive.json");
            let key = crate::vault::tests::FixedKey([8; crate::vault::KEY_LEN]);
            let disk = Vault::open(&key);
            let mut prior = Archive::open(path.clone(), disk.clone());
            prior.add(entry("old", "https://old.example/", "old")).unwrap();
            if sync {
                assert!(disk.write(&path.with_extension("user-deleted"), DELETIONS_LABEL, br#"["prior"]"#).unwrap());
            }
            let mut locked = Archive::open(path.clone(), Vault::memory_only());
            locked.set_sync_enabled(sync);
            let original = std::fs::metadata(&dir).unwrap().permissions();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            let cleared = locked.clear_checked();
            std::fs::set_permissions(&dir, original).unwrap();
            assert_eq!(cleared, (0, false));
            assert!(path.is_file());
            drop(locked);
            let direct = Archive::open(path.clone(), disk.clone()).search("").len();
            let vault = Vault::memory_only();
            let mut next = Archive::open(path.clone(), vault.clone());
            next.set_sync_enabled(sync);
            next.add(entry("new", "https://new.example/", "new")).unwrap();
            assert!(vault.retry(&key));
            next.merge_from_disk();
            let saved = Archive::open(path, disk);
            let ids: Vec<_> = saved.all().iter().map(|e| e.id.as_str()).collect();
            let _ = std::fs::remove_dir_all(dir);
            assert_eq!((direct, ids), (0, vec!["new"]), "sync={sync}");
            assert_eq!(saved.user_deleted().contains("prior"), sync);
            assert_eq!(saved.user_deleted().contains("old"), sync);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn failed_wipe_journal_survives_restart_until_ack() {
        use std::os::unix::fs::PermissionsExt;
        for delayed in [false, true] {
            let dir = crate::vault::tests::temp_dir("archive-wipe-journal-restart");
            let path = dir.join("archive.json");
            let key = crate::vault::tests::FixedKey([8; crate::vault::KEY_LEN]);
            let disk = Vault::open(&key);
            let mut a = Archive::open(path.clone(), disk.clone());
            a.set_sync_enabled(true);
            a.add(entry("prior", "https://prior.example/", "prior")).unwrap();
            a.take_by_user("prior").unwrap();
            a.add(entry("old", "https://old.example/", "old")).unwrap();
            let original = std::fs::metadata(&dir).unwrap().permissions();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            let result = a.clear_checked();
            drop(a);
            std::fs::set_permissions(&dir, original).unwrap();
            assert_eq!(result, (1, false));
            assert_eq!(load(&disk, &path)[0].id, "old");
            let vault = if delayed { Vault::memory_only() } else { disk.clone() };
            let mut next = Archive::open(path.clone(), vault.clone());
            next.set_sync_enabled(true);
            if delayed {
                assert_eq!(next.clear_checked(), (0, false));
                assert!(path.is_file());
                assert!(vault.retry_held(&key));
                next.merge_from_disk();
                vault.release_writes();
            }
            let visible = next.all().len();
            let deleted = next.user_deleted().clone();
            let ack = ["old".into()].into();
            let new = entry("new", "https://new.example/", "new");
            if delayed {
                next.add(new).unwrap();
                let original = std::fs::metadata(&dir).unwrap().permissions();
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
                let failed = next.acknowledge_user_deletions(&ack);
                std::fs::set_permissions(&dir, original).unwrap();
                assert!(failed.is_err());
                assert_eq!(next.user_deleted(), &deleted);
                next = Archive::open(path.clone(), disk.clone());
                next.set_sync_enabled(true);
                assert_eq!(next.user_deleted(), &deleted);
                next.acknowledge_user_deletions(&ack).unwrap();
            } else {
                next.acknowledge_user_deletions(&ack).unwrap();
                next.add(new).unwrap();
            }
            let after = Archive::open(path, disk);
            let _ = std::fs::remove_dir_all(dir);
            assert_eq!((visible, deleted), (0, ["old".into(), "prior".into()].into()), "delayed={delayed}");
            assert_eq!(after.user_deleted(), &["prior".into()].into());
            assert_eq!(after.all().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["new"]);
        }
    }

    /// A wipe that could not read the archive (no key) nor unlink it recorded no ids. Retrying once the key arrives must
    /// still report the retained rows as sync deletions before unlinking the file.
    #[cfg(unix)]
    #[test]
    fn retried_wipe_collects_the_deletion_ids_of_the_retained_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::vault::tests::temp_dir("archive-wipe-retry-ids");
        let path = dir.join("archive.json");
        let key = crate::vault::tests::FixedKey([8; crate::vault::KEY_LEN]);
        let disk = Vault::open(&key);
        Archive::open(path.clone(), disk.clone()).add(entry("old", "https://old.example/", "old")).unwrap();
        let vault = Vault::memory_only();
        let mut a = Archive::open(path.clone(), vault.clone());
        a.set_sync_enabled(true);
        let original = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let first = a.clear_checked();
        std::fs::set_permissions(&dir, original).unwrap();
        assert_eq!(first, (0, false));
        assert!(path.is_file() && a.user_deleted().is_empty());
        // Still no key: the file is kept rather than unlinked with its ids unknown.
        assert_eq!(a.clear_checked(), (0, false));
        assert!(path.is_file());
        assert!(vault.retry(&key));
        assert_eq!(a.clear_checked(), (0, true));
        assert!(!path.exists() && a.user_deleted().contains("old") && a.all().is_empty());
        let restarted = Archive::open(path, disk);
        assert!(restarted.user_deleted().contains("old") && restarted.all().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The key was reset after a failed wipe attached an encrypted journal to the archive file. The journal can never be
    /// opened again; it must not refuse every new archive row for good.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_unopenable_pending_wipe_journal_after_a_key_reset_does_not_block_new_rows() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::vault::tests::temp_dir("archive-wipe-key-reset");
        let path = dir.join("archive.json");
        let (old_key, new_key) = (Vault::with_key(&[8; 32]), Vault::with_key(&[9; 32]));
        let mut a = Archive::open(path.clone(), old_key.clone());
        a.set_sync_enabled(true);
        a.add(entry("old", "https://old.example/", "old")).unwrap();
        let original = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(a.clear_checked(), (1, false));
        std::fs::set_permissions(&dir, original).unwrap();
        drop(a);
        assert!(matches!(retained_wipe::read(&Archive::open(path.clone(), old_key)), retained_wipe::PendingAttr::Opened(_)));
        let mut next = Archive::open(path.clone(), new_key.clone());
        next.set_sync_enabled(true);
        assert!(next.add_durable(entry("new", "https://new.example/", "new")).unwrap(), "the unopenable journal refused a new row");
        next.add(entry("newer", "https://newer.example/", "newer")).unwrap();
        let saved = Archive::open(path, new_key);
        let ids: Vec<_> = saved.all().iter().map(|e| e.id.as_str()).collect();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(ids, ["newer", "new"]);
    }

    #[cfg(unix)]
    #[test]
    fn failed_wipe_keeps_new_rows_and_commits_them_before_sync_ack() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::vault::tests::temp_dir("archive-wipe-ack");
        let path = dir.join("archive.json");
        let vault = Vault::with_key(&[8; 32]);
        let mut a = Archive::open(path.clone(), vault.clone());
        a.set_sync_enabled(true);
        a.add(entry("old", "https://old.example/", "old")).unwrap();
        let original = std::fs::metadata(&dir).unwrap().permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let cleared = a.clear_checked();
        let added = a.add(entry("new", "https://new.example/", "new"));
        std::fs::set_permissions(&dir, original).unwrap();
        assert_eq!(cleared, (1, false));
        assert!(added.is_err() && a.user_deleted().contains("old"));
        assert_eq!(load(&vault, &path)[0].id, "old");
        a.acknowledge_user_deletions(&["old".into()].into()).unwrap();
        let restarted = Archive::open(path, vault);
        assert_eq!(restarted.search("").iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["new"]);
        assert!(restarted.user_deleted().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sync_ack_cannot_resurrect_a_reopened_entry_after_a_failed_rewrite() {
        let dir = crate::vault::tests::temp_dir("archive-reopen-ack");
        let path = dir.join("archive.json");
        let vault = Vault::with_key(&[9; 32]);
        Archive::open(path.clone(), vault.clone()).add(entry("old", "https://old.example/", "old")).unwrap();
        let journal = path.with_extension("user-deleted");
        std::fs::create_dir(&journal).unwrap();
        let mut archive = Archive::open(path.clone(), vault.clone());
        archive.set_sync_enabled(true);
        archive.begin_reopen("old").unwrap();
        archive.end_reopen("old", true).unwrap();
        std::fs::remove_dir(&journal).unwrap();
        archive.acknowledge_user_deletions(&["old".into()].into()).unwrap();
        drop(archive);
        let reopened = Archive::open(path, vault);
        assert!(reopened.search("").is_empty());
        assert!(reopened.user_deleted().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_archive_read_failure_blocks_auto_close_until_the_original_is_merged() {
        let dir = crate::vault::tests::temp_dir("archive-retry-read");
        let path = dir.join("archive.json");
        let original = dir.join("old");
        let vault = Vault::with_key(&[5; 32]);
        let mut old = Archive::open(original.clone(), vault.clone());
        old.add(entry("old", "https://old.example/", "old")).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut archive = Archive::open(path.clone(), vault.clone());
        let new = entry("new", "https://new.example/", "new");
        assert!(!archive.add_durable(new.clone()).unwrap());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(original, &path).unwrap();
        assert!(archive.add_durable(new).unwrap());
        let reopened = Archive::open(path, vault);
        assert_eq!(reopened.all().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["new", "old"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 복호화는 됐지만 JSON이 아닌 파일도 지우지 않고 격리한다. 읽기 오류(파일 자리의 폴더)는 깨진 것이 아니라 그대로 둔다.
    #[test]
    fn invalid_content_is_quarantined_but_a_read_error_leaves_the_file_alone() {
        let dir = crate::vault::tests::temp_dir("archive-invalid");
        let v = Vault::with_key(&[4; 32]);
        let path = dir.join("session.json");
        v.write(&path, "session", b"this is not json").unwrap();
        let got: Option<Vec<Entry>> = load_json(&v, &path, "session");
        assert!(got.is_none() && !path.exists());
        assert_eq!(quarantined(&dir).len(), 1);
        // 읽기 오류: 파일 자리에 폴더가 있다. 지우지도 옮기지도 않는다
        let blocker = dir.join("archive.json");
        std::fs::create_dir(&blocker).unwrap();
        let got: Option<Vec<Entry>> = load_json(&v, &blocker, LABEL);
        assert!(got.is_none() && blocker.is_dir());
        assert_eq!(quarantined(&dir).len(), 1, "a read error is not corruption");
        // 키가 없는 실행에서 만난 암호 파일도 그대로 둔다
        let sealed = dir.join("sealed.json");
        v.write(&sealed, "archive", b"[]").unwrap();
        let got: Option<Vec<Entry>> = load_json(&Vault::memory_only(), &sealed, "archive");
        assert!(got.is_none() && sealed.exists() && quarantined(&dir).len() == 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_close_requires_a_write_and_keeps_the_previous_row_at_capacity() {
        let vault = Vault::memory_only();
        let path = std::env::temp_dir().join(format!("trcore-archive-held-{}.json", crate::util::new_id()));
        let mut archive = Archive::open(path.clone(), vault.clone());
        archive.max_entries = 1;
        let first = entry("first", "https://one.example/", "one");
        archive.add(first.clone()).unwrap();
        for held in [false, true] {
            if held {
                assert!(vault.retry_held(&crate::vault::tests::FixedKey([6; crate::vault::KEY_LEN])));
            }
            assert!(!archive.add_durable(entry("second", "https://two.example/", "two")).unwrap());
            assert_eq!(archive.all(), std::slice::from_ref(&first));
            assert!(!path.exists());
        }
    }

    #[test]
    fn persists_searches_and_takes() {
        let path = std::env::temp_dir().join(format!("trcore-archive-{}.json", crate::util::new_id()));
        let mut a = Archive::open(path.clone(), Vault::default());
        a.add(entry("1", "https://namu.wiki/w/Rust", "러스트 - 나무위키")).unwrap();
        a.add(entry("2", "https://apple.com/kr", "Apple (KR)")).unwrap();
        assert_eq!(a.all()[0].id, "2");
        assert_eq!(a.search("나무위키 rust").len(), 1);
        assert_eq!(a.search("APPLE").len(), 1);
        assert_eq!(a.search("").len(), 2);
        assert!(a.search("없는말").is_empty());
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(9).any(|w| w == b"namu.wiki") && !raw.windows(5).any(|w| w == b"Apple"));
        let b = Archive::open(path.clone(), Vault::default());
        assert_eq!(b.all().len(), 2);
        let mut b = b;
        assert_eq!(b.take("1").unwrap().unwrap().url, "https://namu.wiki/w/Rust");
        assert!(b.take("1").unwrap().is_none());
        assert_eq!(Archive::open(path.clone(), Vault::default()).all().len(), 1);
        let _ = std::fs::remove_file(path);
    }

    /// 다시 열기는 항목을 목록 화면에서 바로 감추되 파일에서는 새 탭이 생긴 뒤에야 지운다. 탭을 열지 못하면 목록에 다시 보이고,
    /// 그 사이 앱이 끝나면(다시 읽은 목록) 항목이 남아 있다. 예전에는 항목을 먼저 지우고 저장해, 탭을 열지 못하면 둘 다 없어졌다.
    #[test]
    fn a_reopened_entry_leaves_the_file_only_after_its_tab_exists() {
        let path = std::env::temp_dir().join(format!("trcore-archive-reopen-{}.json", crate::util::new_id()));
        let mut a = Archive::open(path.clone(), Vault::default());
        a.add(entry("1", "https://a.example/", "A")).unwrap();
        a.add(entry("2", "https://b.example/", "B")).unwrap();
        assert_eq!(a.begin_reopen("1").map(|e| e.url).as_deref(), Some("https://a.example/"));
        assert!(a.begin_reopen("1").is_none(), "a second press does not open a second tab");
        assert!(a.begin_reopen("nope").is_none());
        assert_eq!(a.search("").iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["2"], "hidden from the list at once");
        // 앱이 탭을 열기 전에 끝났다: 파일에는 그대로 있다
        assert_eq!(Archive::open(path.clone(), Vault::default()).search("").len(), 2);
        // 탭을 열지 못했다: 목록에 다시 보인다
        a.end_reopen("1", false).unwrap();
        assert_eq!(a.search("").len(), 2);
        // 열었다: 이제 지우고 저장한다
        assert!(a.begin_reopen("1").is_some());
        a.end_reopen("1", true).unwrap();
        assert_eq!(a.search("").iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["2"]);
        assert_eq!(Archive::open(path.clone(), Vault::default()).all().iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["2"]);
        // 끝난 다시 열기를 또 끝내도 다른 항목을 건드리지 않는다
        a.end_reopen("2", true).unwrap();
        assert_eq!(a.all().len(), 1);
        let _ = std::fs::remove_file(path);
    }

    /// 다시 열어 탭이 생겼는데 파일을 다시 쓰지 못하면 그 항목은 목록에 보이지 않은 채 지울 것으로 남고, 다음에 파일을 쓸 때(다른 보관, 앱을 끝낼 때) 빠진다.
    /// 예전에는 메모리에서만 지워 다음 실행이 옛 파일의 항목을 다시 보여 같은 탭을 두 번 열게 했다.
    #[test]
    fn a_reopened_entry_whose_removal_could_not_be_written_is_removed_at_the_next_write() {
        let path = std::env::temp_dir().join(format!("trcore-archive-pending-{}.json", crate::util::new_id()));
        let bad = std::env::temp_dir().join(format!("trcore-no-such-dir-{}", crate::util::new_id())).join("archive.json");
        let mut a = Archive::open(path.clone(), Vault::default());
        a.add(entry("1", "https://a.example/", "A")).unwrap();
        a.add(entry("2", "https://b.example/", "B")).unwrap();
        assert!(a.begin_reopen("1").is_some());
        a.path = bad.clone();
        assert!(a.end_reopen("1", true).is_err(), "the rewrite failed");
        assert_eq!(a.search("").iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["2"], "not shown while its removal is pending");
        assert!(a.begin_reopen("1").is_none(), "it cannot be reopened a second time");
        assert!(!a.retry_removals(), "still failing");
        assert_eq!(Archive::open(path.clone(), Vault::default()).all().len(), 2, "the file still has it");
        // 다음 쓰기(다른 보관)가 함께 지운다
        a.path = path.clone();
        a.add(entry("3", "https://c.example/", "C")).unwrap();
        let ids = |a: &Archive| a.all().iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&a), ["3", "2"]);
        assert_eq!(ids(&Archive::open(path.clone(), Vault::default())), ["3", "2"]);
        // 앱을 끝낼 때 다시 써 보는 길
        assert!(a.begin_reopen("2").is_some());
        a.path = bad;
        let _ = a.end_reopen("2", true);
        a.path = path.clone();
        assert!(a.retry_removals());
        assert_eq!(ids(&Archive::open(path.clone(), Vault::default())), ["3"]);
        let _ = std::fs::remove_file(path);
    }

    /// 키를 늦게 받는 동안(쓰기가 막힌 `retry_held`) 보관 항목이 더해져도 디스크의 옛 보관 목록은 그대로고,
    /// 합친 뒤 쓰기를 열고 flush하면 옛 항목과 키 없이 쌓은 항목이 모두 파일에 남는다. `retry`로 쓰기를 먼저 열어도 저장 전에 옛 목록을 합친다.
    #[test]
    fn an_archive_addition_while_the_key_arrives_does_not_replace_the_old_archive() {
        use crate::vault::tests::FixedKey;
        let key = [3u8; crate::vault::KEY_LEN];
        let path = std::env::temp_dir().join(format!("trcore-archive-late-{}.json", crate::util::new_id()));
        let mut old = Archive::open(path.clone(), Vault::with_key(&key));
        old.add(entry("old", "https://old.example/", "old")).unwrap();

        // 키 없이 시작: 옛 목록은 열지 못하고, 이번 실행에 보관한 항목은 메모리에만 있다
        let vault = Vault::open(&crate::vault::Unavailable("denied"));
        let mut a = Archive::open(path.clone(), vault.clone());
        a.add(entry("new1", "https://new.example/1", "new1")).unwrap();
        assert!(vault.retry_held(&FixedKey(key)));
        // 합치기 전에 보관 항목이 하나 더 생긴다
        a.add(entry("new2", "https://new.example/2", "new2")).unwrap();
        assert_eq!(load(&Vault::with_key(&key), &path).iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["old"], "the old archive on disk is untouched while writes are held");
        a.merge_from_disk();
        vault.release_writes();
        a.flush();
        let mut ids: Vec<String> = load(&Vault::with_key(&key), &path).into_iter().map(|e| e.id).collect();
        ids.sort();
        assert_eq!(ids, ["new1", "new2", "old"]);

        // Even if writes are released first, the unread file must be merged before replacement.
        let _ = std::fs::remove_file(&path);
        let mut old = Archive::open(path.clone(), Vault::with_key(&key));
        old.add(entry("old", "https://old.example/", "old")).unwrap();
        let vault = Vault::open(&crate::vault::Unavailable("denied"));
        let mut b = Archive::open(path.clone(), vault.clone());
        assert!(vault.retry(&FixedKey(key)));
        b.add(entry("racer", "https://racer.example/", "racer")).unwrap();
        assert_eq!(load(&Vault::with_key(&key), &path).iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["racer", "old"]);
        let _ = std::fs::remove_file(path);
    }

    /// 옛 판의 평문 목록은 키가 있으면 그 자리에서 암호화되고, 키가 없으면 읽은 뒤 지운다. 깨진 파일은 지우고 빈 목록으로 시작한다.
    #[test]
    fn plaintext_archive_is_migrated_or_removed() {
        let path = std::env::temp_dir().join(format!("trcore-archive-{}.json", crate::util::new_id()));
        let old = serde_json::to_vec(&vec![entry("1", "https://old.example/zq-marker", "옛 탭")]).unwrap();
        std::fs::write(&path, &old).unwrap();
        let a = Archive::open(path.clone(), Vault::default());
        assert_eq!(a.all().len(), 1);
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(b"TRV1") && !raw.windows(9).any(|w| w == b"zq-marker"));
        assert_eq!(Archive::open(path.clone(), Vault::default()).all()[0].title, "옛 탭");

        std::fs::write(&path, &old).unwrap();
        let mut m = Archive::open(path.clone(), Vault::memory_only());
        assert_eq!(m.all().len(), 1);
        assert!(!path.exists(), "plaintext must not stay on disk when there is no key");
        m.add(entry("2", "https://b.example/", "b")).unwrap();
        assert!(!path.exists() && m.all().len() == 2);

        std::fs::write(&path, b"TRV1 truncated").unwrap();
        assert!(Archive::open(path.clone(), Vault::default()).all().is_empty());
        assert!(!path.exists());
    }
}
