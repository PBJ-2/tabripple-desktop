//! 세션 저장·복원. 크롬은 창을 하나씩 닫는 방식으로 끝나는 앱의 탭을 사용자가 닫은 것으로 보고 다음 실행에 되살리지 않는다(Cmd+Q도 그렇다).
//! 그래서 컨트롤러가 열린 탭을 창별로 계속 `<data_dir>/session.json`에 저장하고, 다음 실행 때 되살린다.
//!
//! - 저장: 창마다 탭 줄 순서대로 (원래 주소, 제목, 복사본 id, 활성 여부, 스크롤). 동결 탭은 원래 주소로 적는다.
//! - 복원: 활성 탭은 진짜 페이지로 열고(스크롤도 맞춘다), 나머지는 동결 화면으로 연다. 저장된 복사본이 아직 있으면 그 복사본을,
//!   없으면 복사본 없이 제목·주소만 보여 주는 가벼운 자리표시 화면을 쓴다. 자리표시 탭은 열어 보거나 눌러야 진짜 페이지로 되살아난다.
//! - 핀 고정 상태는 되살리지 못한다: 크로미움에 탭을 고정하라고 시키는 CDP 명령이 없다(저장은 해 둔다).
use crate::controller::{Inner, Restore};
use crate::error::Result;
use crate::frozen_url;
use crate::store::{Fidelity, Meta};
use crate::tabs::Tab;
use crate::util::{is_http, new_id};
use crate::vault::Vault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const FILE: &str = "session.json";
/// 시작 설정이 "새 탭 페이지"·"특정 페이지"라 되살리지 않은 지난 세션을 남겨 두는 파일(같은 암호 이름).
pub const PREV_FILE: &str = "session-prev.json";
/// 에이전트 작업공간을 저장하는 파일(에이전트가 쓴다. 지우기가 함께 지우도록 이름은 코어가 쥔다).
pub const WORKSPACES_FILE: &str = "workspaces.json";
/// 세션 파일의 암호 이름(`vault`의 AAD).
const LABEL: &str = "session";
/// 탭이 닫힌 뒤 세션을 저장하기까지 모으는 시간.
const SAVE_DEBOUNCE_MS: u64 = 250;
/// 주기 저장에서 스크롤 자리·창 위치만 바뀐 세션을 모아 쓰는 간격(`SessionSink::save_batched`). 스크롤하는 동안 매초 쓰지 않는다.
const MINOR_SAVE_MS: u64 = 10_000;

pub(crate) type PaneReadings = Vec<(String, i64, i64)>;

pub(crate) fn apply_readings(fid: &mut Fidelity, readings: &PaneReadings) {
    for (sel, x, y) in readings {
        if let Some(inner) = fid.inner.as_mut().filter(|p| p.sel == *sel) {
            (inner.x, inner.y) = (*x, *y);
        }
        if let Some(pane) = fid.panes.iter_mut().find(|p| p.sel == *sel) {
            (pane.x, pane.y) = (*x, *y);
        }
    }
}

/// 세션 파일 쓰기 창구. 잠금 안에서 탭을 찍고 닫힘 여부를 보므로, 마지막 저장 뒤에 늦게 도착한 평소 저장이 파일을 되돌리지 못한다.
#[derive(Default)]
pub(crate) struct SessionSink {
    /// 마지막으로 쓴 내용(같으면 다시 쓰지 않는다). 이 잠금이 파일 쓰기 전체를 지킨다.
    last: Mutex<String>,
    // A failed startup backup must precede *every* replacement, including a late unlock or quit.
    backup: Mutex<Backup>,
    // Startup owns the read through publication of readiness; unlock owns begin_merge
    // through end_merge. Either can run first, without waiting for the other to start.
    pub(crate) restore_turn: tokio::sync::Mutex<()>,
    // Only re-read for restoration if startup already tried and found no readable session.
    awaiting_unlock: AtomicBool,
    // A failed wipe can leave either file behind. Each becomes readable again only
    // when its own writer has replaced it, not just when the key arrives.
    discard_session: AtomicBool,
    pub(crate) discard_previous: AtomicBool,
    pub(crate) pane_readings: Mutex<std::collections::HashMap<(String, String), PaneReadings>>,
    /// 주기 저장(`save_batched`)이 마지막으로 쓴 내용의 해시, 그 내용의 스크롤 자리·창 위치를 뺀 모습, 그때 시각(ms). `last`를 쥔 채로만 잡는다.
    /// 해시가 `last`와 다르면 그 뒤에 다른 길이 썼다는 뜻이라 뺀 모습을 비교에 쓰지 않는다.
    batched: Mutex<(u64, String, u64)>,
    /// 마지막 저장이 끝났다(앱이 끝나는 중). 잠금 안에서만 바꾸고, 읽기만 잠금 없이 한다.
    closed: AtomicBool,
    /// 마지막 저장이 쓰지 못한 내용(키가 없어 쓰지 못했다): 끝내기를 시작한 순간의 모습이다. 키를 늦게 받으면 닫히는 탭으로 줄어든 상태가 아니라 이것을 쓴다(`write_closed`).
    /// 종료가 취소되면(`reopen`) 버리고, 세션 파일을 지우면(`forget`) 함께 버린다. `last`를 쥔 채로만 잡는다.
    held: Mutex<Option<String>>,
    /// 키를 늦게 받아 옛 세션을 합치는 중이다(`begin_merge`~`end_merge`). 이 동안 시작된 마지막 저장은 쓰지 않고 끝내기 시작 순간의 모습을 쥐기만 한다(`held`):
    /// 합치기가 끝나야 옛 탭이 함께 적히기 때문이다. `last`를 쥔 채로만 바꾼다.
    merging: AtomicBool,
    // During a late restore, freeze the target identities accounted for at quit. A
    // createTarget reply can arrive after its tab was already saved or closed.
    quit_targets: Mutex<Option<HashSet<String>>>,
    /// 세션 파일을 실제로 쓸 때마다 부르는 곳(앱이 "세션 저장 안 됨" 표지를 지우는 데 쓴다, `Controller::on_session_written`). 평소 저장도 포함한다.
    written: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 마지막 저장이 디스크 쓰기 오류(디스크가 가득 찼다 등)로 실패해 쥔 내용(`held`)이 아직 쓰이지 않았다. 키가 없어 쓰지 않은 것은 실패가 아니다
    /// (그때는 앱이 끝내기 전에 키체인 경고로 묻는다). 쥔 내용을 쓰거나 버리면(`write_closed`·`end_merge`·`reopen`·`forget`) 내린다.
    /// 앱은 끝내기 전에 이 표지를 보고 다시 써 보고, 그래도 안 되면 사용자에게 묻는다(`Controller::session_write_failed`).
    failed: AtomicBool,
}

/// 쓴 내용을 알아보는 해시(`SessionSink::batched`). 내용을 한 벌 더 쥐지 않으려는 것이다.
fn digest(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[derive(Default)]
struct Backup {
    generation: u64,
    pending: Option<(SavedSession, std::sync::Weak<Inner>)>,
    // A missing POST copy opens with a fresh lazy page id. Only that placeholder
    // can stand in for the receipt on a retry of this backup.
    placeholders: std::collections::HashMap<String, String>,
    // Only targets created by this manual restore may count as a redirected retry.
    requested: std::collections::HashMap<String, String>,
}

impl SessionSink {
    pub(crate) fn open(dir: &Path) -> Self {
        Self {
            discard_session: AtomicBool::new(crate::wipe::was_wiped(&dir.join(FILE))),
            discard_previous: AtomicBool::new(crate::wipe::was_wiped(&dir.join(PREV_FILE))),
            ..Self::default()
        }
    }

    pub(crate) fn startup_copies(&self, vault: &Vault, dir: &Path) -> HashSet<String> {
        [(FILE, &self.discard_session), (PREV_FILE, &self.discard_previous)].into_iter()
            .filter(|(_, discarded)| !discarded.load(Ordering::SeqCst))
            .filter_map(|(file, _)| load(vault, &dir.join(file)))
            .flat_map(|saved| saved.copies()).collect()
    }

    pub fn set_written_hook(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.written.lock().unwrap() = Some(f);
    }

    fn flush_backup(&self, vault: &Vault, path: &Path) -> std::io::Result<bool> {
        let mut backup = self.backup.lock().unwrap();
        let Some((saved, owner)) = &backup.pending else { return Ok(true) };
        if !vault.write(&path.with_file_name(PREV_FILE), LABEL, &serde_json::to_vec(saved)?)? {
            return Ok(false);
        }
        self.discard_previous.store(false, Ordering::SeqCst);
        if let Some(inner) = owner.upgrade() {
            inner.prev_fresh.store(true, Ordering::SeqCst);
        }
        backup.generation += 1;
        backup.placeholders.clear();
        backup.requested.clear();
        backup.pending = None;
        Ok(true)
    }

    /// 세션 파일을 쓴다. 디스크에 실제로 썼으면 Ok(true)이고 그때 `written`을 부른다. 키가 없거나 쓰기가 막혀 쓰지 않았으면 Ok(false), 쓰다가 실패하면 Err.
    fn write_file(&self, vault: &Vault, path: &Path, json: &str) -> std::io::Result<bool> {
        // A save can pass the fast readiness check before begin_merge and take `last`
        // only after release_writes. Check again here, under the writer lock.
        if self.merging.load(Ordering::SeqCst) || !self.flush_backup(vault, path)? {
            return Ok(false);
        }
        let r = vault.write(path, LABEL, json.as_bytes());
        match &r {
            Ok(true) => {
                self.discard_session.store(false, Ordering::SeqCst);
                let hook = self.written.lock().unwrap().clone();
                if let Some(f) = hook {
                    f();
                }
            }
            Ok(false) => {}
            Err(e) => crate::trace::log(format!("session: the session file could not be written: {e}")),
        }
        r
    }

    /// 마지막 저장이 쓰기 오류로 실패해 끝내기 시작 순간의 세션이 아직 디스크에 없다(`failed`).
    pub fn write_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 키를 늦게 받아 합치기를 시작한다: 저장을 쉬려고 `ready`(세션 저장 허용)를 내리고, 내려진 것이 합치기 때문이었음을 표시한다. 전에 허용돼 있었는가를 돌려준다.
    /// 잠금 안에서 하므로 그 사이 끝내기가 시작되어도 마지막 저장(`finish_with`)은 "허용이 내려갔다"와 "합치는 중"을 함께 본다.
    /// 허용돼 있지 않았다면(복원이 아직 돌지 않았다) 합치는 중으로 표시하지 않는다: 그때의 탭 표는 세션이 아니다.
    pub fn begin_merge(&self, ready: &AtomicBool) -> bool {
        let _last = self.last.lock().unwrap();
        let was_ready = ready.swap(false, Ordering::SeqCst);
        self.merging.store(was_ready, Ordering::SeqCst);
        was_ready
    }

    /// 합치기가 끝났다: 저장을 되돌리고(`was_ready`면 `ready`를 올린다) 곧바로 한 번 저장한다. 잠금 안에서 하므로 되돌리는 순간과 저장 사이에 끝내기가 끼어들지 못한다.
    /// `snap(닫혔는가, 쥔 내용)`은 쓸 내용을 돌려준다. 닫혀 있으면 닫힌 뒤에도 쓰는 길(`write_closed`)과 같다.
    /// 세션 파일이 이 순간의 탭을 담게 됐는가를 돌려준다(이미 같은 내용이 적혀 있거나 이번에 썼다). 쓸 내용이 없으면(`snap`이 None) 쓸 것이 없으니 true,
    /// 쓰기에 실패하면(디스크가 가득 찼다 등) false다: 호출한 쪽이 "크로미움 세션은 더는 유일한 기록이 아니다"를 이 값으로 정한다.
    pub fn end_merge(&self, vault: &Vault, path: &Path, ready: &AtomicBool, was_ready: bool, snap: impl FnOnce(bool, Option<&str>) -> Option<String>) -> bool {
        let mut last = self.last.lock().unwrap();
        self.merging.store(false, Ordering::SeqCst);
        if was_ready {
            ready.store(true, Ordering::SeqCst);
        }
        let mut held = self.held.lock().unwrap();
        let closed = self.is_closed();
        let Some(json) = snap(closed, held.as_deref()) else { return true };
        if *last != json {
            let result = self.write_file(vault, path, &json);
            if !matches!(result, Ok(true)) {
                if closed {
                    // Retry the merge result, not the pre-unlock snapshot or a shrinking tab table.
                    *held = Some(json);
                    self.failed.store(result.is_err(), Ordering::SeqCst);
                }
                return false;
            }
            *last = json;
        }
        *held = None;
        self.failed.store(false, Ordering::SeqCst);
        true
    }

    /// 평소 저장. `snap`은 잠금을 잡은 뒤에 불러 그 시점의 내용을 받는다. 금고로 암호화해 쓰고, 키가 없는 실행이면 쓰지 않는다.
    /// 끝나는 중(닫혔다)이면 잠금을 잡기 전에 그만둔다: 마지막 저장을 다시 쓰는 쪽이 멈춘 디스크에 걸려 잠금을 쥐고 있으면, 끝내는 동안의 주기 저장과
    /// 탭이 닫혀 도는 저장이 그 잠금을 기다리느라 런타임의 일꾼을 모두 막았다(닫힌 뒤의 평소 저장은 어차피 쓰지 않는다).
    pub fn save(&self, vault: &Vault, path: &Path, snap: impl FnOnce() -> Option<String>) {
        if self.is_closed() {
            return;
        }
        let mut last = self.last.lock().unwrap();
        if self.is_closed() {
            return;
        }
        let Some(json) = snap() else { return };
        if *last != json && matches!(self.write_file(vault, path, &json), Ok(true)) {
            *last = json;
        }
    }

    /// 주기 저장. `save`와 같되 `snap`은 (쓸 내용, 스크롤 자리·창 위치를 뺀 모습)을 준다. 탭을 열고 닫고 옮긴 것처럼 뺀 모습이 바뀌었으면 곧바로 쓰고,
    /// 스크롤 자리·창 위치만 바뀌었으면 이 길로 마지막으로 쓴 뒤 `MINOR_SAVE_MS`가 지났을 때 쓴다. 미룬 것은 다음 주기나 마지막 저장(`finish`)이 쓴다.
    /// 비교는 파일에 마지막으로 쓴 내용과 한다: 그 뒤 다른 길(`save` 등)이 썼으면 이 길의 기록은 낡았으므로 곧바로 쓴다.
    pub fn save_batched(&self, vault: &Vault, path: &Path, now: u64, snap: impl FnOnce() -> Option<(String, String)>) {
        if self.is_closed() {
            return;
        }
        let mut last = self.last.lock().unwrap();
        if self.is_closed() {
            return;
        }
        let Some((json, key)) = snap() else { return };
        if *last == json {
            return;
        }
        let mut batched = self.batched.lock().unwrap();
        if batched.0 == digest(&last) && batched.1 == key && now.saturating_sub(batched.2) < MINOR_SAVE_MS {
            return;
        }
        if matches!(self.write_file(vault, path, &json), Ok(true)) {
            *batched = (digest(&json), key, now);
            *last = json;
        }
    }

    /// 마지막 저장: 쓰고 닫는다. 이미 닫혔다면(종료 중 다시 호출) 닫히는 탭으로 줄어든 상태를 덮어쓰지 않도록 아무것도 하지 않는다.
    pub fn finish(&self, vault: &Vault, path: &Path, snap: impl FnOnce() -> Option<String>) {
        self.finish_with(vault, path, |_| snap());
    }

    /// `finish`와 같되 `snap`이 합치는 중인가(`begin_merge`)를 받는다. 합치는 중이면 쓰지 않고 끝내기 시작 순간의 모습만 쥔다:
    /// 지금 쓰면 옛 세션의 탭이 빠진 채 디스크의 옛 세션을 덮어쓰고, 쓰지 않고 쥐지도 않으면 합치기가 끝난 뒤 닫힌 탭으로 줄어든 탭 표를 쓰게 된다.
    /// 쥔 내용은 합치기가 끝난 뒤 옛 탭을 더해 쓴다(`end_merge`).
    pub fn finish_with(&self, vault: &Vault, path: &Path, snap: impl FnOnce(bool) -> Option<String>) {
        // 이미 닫혔으면 잠금을 기다리지 않는다(`save`와 같은 까닭: 다시 쓰는 쪽이 잠금을 쥐고 멈춰 있을 수 있다)
        if self.is_closed() {
            return;
        }
        let mut last = self.last.lock().unwrap();
        if self.is_closed() {
            return;
        }
        let merging = self.merging.load(Ordering::SeqCst);
        if let Some(json) = snap(merging) {
            if merging {
                *self.held.lock().unwrap() = Some(json);
            } else if *last != json {
                match self.write_file(vault, path, &json) {
                    Ok(true) => {
                        *last = json;
                        *self.held.lock().unwrap() = None;
                    }
                    // 쓰지 못했다(키가 없다): 키를 늦게 받을 때 쓰도록 끝내기 시작 순간의 모습을 쥐고 있는다
                    Ok(false) => *self.held.lock().unwrap() = Some(json),
                    // 쓰다가 실패했다(디스크가 가득 찼다 등): 같은 모습을 쥐고 실패로 적는다. 앱이 끝내기 전에 다시 써 보고(`write_closed`), 안 되면 사용자에게 묻는다
                    Err(_) => {
                        *self.held.lock().unwrap() = Some(json);
                        self.failed.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        self.closed.store(true, Ordering::SeqCst);
    }

    /// 닫힌 뒤에도 쓰는 마지막 저장: 앱이 끝나는 중에 키를 늦게 받았을 때(`Controller::vault_unlocked`) 막 닫힌 창구가 거절했던 마지막 세션을 쓴다.
    /// `snap`은 마지막 저장이 쥐고 있던 내용(`held`)을 받는다: 있으면 그것이 끝내기 시작 순간의 모습이므로 지금 열린 탭(그 뒤 닫힌 탭이 빠졌다)을 다시 찍지 않고 그것을 쓴다.
    /// 닫혀 있지 않으면 평소 저장과 같다. 쓴 뒤에도 닫힌 채로 남는다. 쓰지 못하면 쥔 내용은 그대로 둔다(다음에 다시 쓴다).
    /// 쓰다가 실패했으면 false(쓰기 오류 표지 `failed`가 남는다). 쓸 것이 없거나, 썼거나, 키가 없어 쓰지 않았으면 true.
    pub fn write_closed(&self, vault: &Vault, path: &Path, snap: impl FnOnce(Option<&str>) -> Option<String>) -> bool {
        let mut last = self.last.lock().unwrap();
        let mut held = self.held.lock().unwrap();
        let Some(json) = snap(held.as_deref()) else { return true };
        if *last == json {
            *held = None;
            self.failed.store(false, Ordering::SeqCst);
            return true;
        }
        match self.write_file(vault, path, &json) {
            Ok(true) => {
                *last = json;
                *held = None;
                self.failed.store(false, Ordering::SeqCst);
                true
            }
            Ok(false) => true,
            Err(_) => {
                self.failed.store(true, Ordering::SeqCst);
                false
            }
        }
    }

    /// 세션 파일을 지우고 마지막으로 쓴 내용을 잊는다(`Controller::wipe_all`). 다음 저장은 그때 열린 탭을 새로 쓴다.
    pub fn forget(&self, path: &Path) -> bool {
        let mut last = self.last.lock().unwrap();
        let cleared = crate::wipe::remove_record(path);
        self.discard_session.store(!cleared, Ordering::SeqCst);
        self.awaiting_unlock.store(false, Ordering::SeqCst);
        last.clear();
        let mut backup = self.backup.lock().unwrap();
        let previous_cleared = crate::wipe::remove_record(&path.with_file_name(PREV_FILE));
        self.discard_previous.store(!previous_cleared, Ordering::SeqCst);
        backup.pending = None;
        backup.generation += 1;
        backup.placeholders.clear();
        backup.requested.clear();
        self.pane_readings.lock().unwrap().clear();
        *self.held.lock().unwrap() = None;
        self.failed.store(false, Ordering::SeqCst);
        cleared && previous_cleared
    }

    /// 닫힘을 푼다. 닫혀 있었으면 true. 쓰지 못해 쥐고 있던 마지막 내용은 버린다: 종료가 취소됐으니 다음 종료가 그때의 탭을 새로 찍는다.
    pub fn reopen(&self) -> bool {
        let _last = self.last.lock().unwrap();
        *self.held.lock().unwrap() = None;
        self.failed.store(false, Ordering::SeqCst);
        self.closed.swap(false, Ordering::SeqCst)
    }
}

/// 탭의 뒤로/앞으로 가기 기록 항목 하나(원래 주소와 제목).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedNav {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// 양식 전송(POST)으로 도착한 항목: 복원할 때 GET으로 저절로 열지 않는 자리표시 화면으로 둔다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub post: bool,
}

/// 저장하는 기록 항목의 상한. 현재 항목 앞 35개와 뒤 14개까지 담는다.
pub const HISTORY_CAP: usize = 50;
const HISTORY_BEFORE: usize = 35;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    /// 원래 주소(동결 탭도 동결 화면 주소가 아니라 원래 주소).
    pub url: String,
    pub title: String,
    /// 동결 탭이 쓰던 복사본 id. 복원 때 아직 디스크에 있으면 그대로 쓴다.
    pub copy: Option<String>,
    pub active: bool,
    pub pinned: bool,
    /// 사용자가 "이 탭 재우지 않기"를 켠 탭(`Tab::keep`): 복원할 때 다시 켠다. 옛 세션 파일에는 없어 꺼진 것으로 읽는다.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// 마지막으로 알던 스크롤 위치(복사본이 있거나 활성 탭이었을 때).
    pub scroll: Option<(i64, i64)>,
    /// Latest HTML copy scroll offsets, indexed by the original pane selector.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_scroll: Vec<(String, i64, i64)>,
    /// 양식 전송(POST)의 결과 문서였다: 복원할 때 GET으로 저절로 열지 않고, 누르면 여는 자리표시 화면으로 연다.
    #[serde(default)]
    pub post: bool,
    /// 뒤로/앞으로 가기 기록(현재 항목 포함, 비었으면 기록을 모른다). 복원할 때 자리표시 화면으로 쌓아 올린다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<SavedNav>,
    /// `history`에서 현재 항목의 자리.
    #[serde(default)]
    pub index: usize,
    /// 속한 탭 그룹(창의 `groups` 번호).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<usize>,
}

/// 탭 그룹 하나: 이름·색·접힘.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedGroup {
    pub title: String,
    pub color: String,
    pub collapsed: bool,
}

/// 창의 위치·크기와 상태(`normal`·`maximized`·`fullscreen`). 크롬 화면 좌표(왼쪽 위가 원점).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedBounds {
    pub left: i64,
    pub top: i64,
    pub width: i64,
    pub height: i64,
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub tabs: Vec<SavedTab>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<SavedGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<SavedBounds>,
}

/// 시작할 때 무엇을 여는가(크롬의 `session.restore_on_startup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    /// 지난번에 중단한 위치에서 다시 시작: 저장된 세션을 되살린다.
    Last,
    /// 새 탭 페이지: 되살리지 않는다. 저장된 세션은 지우지 않고 `session-prev.json`에 남긴다.
    NewTab,
    /// 특정 페이지: 이 주소들을 연다. 저장된 세션은 `NewTab`처럼 남긴다.
    Urls(Vec<String>),
}

/// 되살리는 창을 그 창의 탭이 다 들어올 때까지 보이지 않게 잡아 두는 곳(제품 껍데기가 넣는다, `Controller::set_window_hold`). 없으면 창은 평소처럼 바로 보인다.
/// 왜: 복원은 탭을 하나씩 만들므로(`Target.createTarget`을 차례로 기다린다) 창이 먼저 보이면 탭 줄이 한 칸씩 늘어나는 것이 보였다.
/// 크롬은 창의 탭을 모두 넣은 뒤에 창을 보인다. 잡아 둔 창도 크로미움에는 보이는 창이어서(앱이 투명하게만 둔다) 키 창·마지막 활성 창이 되고, 보통은 이어 만드는 탭이 그 창으로 간다.
/// 그 사이 다른 창이 활성이 되면 탭이 그 창으로 가므로, 복원은 탭마다 든 창을 보고 다른 창에 간 탭을 제 창으로 되돌린다(`stray_moves`).
/// 앱은 잡아 둔 창을 정해진 시간 뒤에는 스스로 보인다: 복원이 멈추거나 실패해도 창이 보이지 않은 채 남지 않는다.
pub trait WindowHold: Send + Sync {
    /// 새 창을 만드는 `Target.createTarget`을 보내기 직전에 부른다: 이 호출이 도는 동안 처음 표시되는 사용자 창을 잡아 둔다. 표 번호를 돌려준다.
    fn arm(&self) -> u64;
    /// 창 만들기 호출이 돌아왔다: 아직 창을 잡지 못한 표는 거둔다(잡은 창은 `release`까지 그대로 둔다).
    fn disarm(&self, token: u64);
    /// 창 만들기 호출이 그 창의 첫 탭(대상 id `target`)을 만들었다(`disarm` 뒤). 잡은 창이 이 탭의 창이 아니면(같은 때 사용자가 연 창) 앱이 그 창을 바로 보인다.
    fn created(&self, _token: u64, _target: &str) {}
    /// 이 표로 잡아 둔 창을 보인다(그 창의 탭을 다 만들었다).
    fn release(&self, token: u64);
    /// 앱이 켜질 때 잡아 둔 시작 창(되살린 첫 창의 탭이 들어가는 창)을 보인다.
    fn release_start(&self);
    /// 잡아 둔 창을 모두 보이고 남은 표를 거둔다(복원이 끝났다).
    fn release_all(&self);
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedSession {
    pub windows: Vec<SavedWindow>,
}

impl SavedSession {
    /// 세션이 쓰는 복사본 id들.
    pub fn copies(&self) -> HashSet<String> {
        self.windows.iter().flat_map(|w| w.tabs.iter().filter_map(|t| t.copy.clone())).collect()
    }
}

/// 닫은 탭 다시 열기(⌘⇧T, 크롬의 `IDC_RESTORE_TAB`)가 무엇을 여는가.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reopen {
    /// 되살리지 않고 남겨 둔 지난 세션: 모든 창을 한 번에 연다.
    PreviousSession,
    /// 크로미움의 닫은 탭·창 목록(이번 실행에서 닫은 탭이나 창을 창째로 연다).
    Chromium,
    /// 열 것이 없다.
    Nothing,
}

/// 크롬은 지난 세션을 닫은 창 묶음으로 닫은 탭 목록의 맨 아래(가장 오래된 항목)에 둔다. 그래서 이번 실행에서 아무것도 닫지 않았다면 지난 세션이 먼저 열리고,
/// 닫은 것이 있으면 그것들을 먼저 되돌린 다음에 지난 세션이 열린다.
/// `offer`: 이번 실행이 지난 세션을 되살리지 않고 남겨 두었고 아직 열지 않았다. `chromium_enabled`: 크로미움이 지금 이 명령을 실행할 수 있다(닫은 항목이 있다).
/// 크로미움 목록에는 지난 실행의 항목(충돌 뒤에 남은 것)이 섞일 수 있으므로, 이번 실행에서 닫은 것이 없는 동안은 지난 세션이 앞선다(`closed_this_run`).
pub fn reopen_plan(offer: bool, chromium_enabled: bool, closed_this_run: bool) -> Reopen {
    if offer && !closed_this_run {
        Reopen::PreviousSession
    } else if chromium_enabled {
        Reopen::Chromium
    } else if offer {
        Reopen::PreviousSession
    } else {
        Reopen::Nothing
    }
}

/// 사용자가 닫은 이 탭을 크로미움이 닫은 탭 목록에 넣는가(`components/sessions/core/tab_restore_service_helper.cc`의 `IsTabInteresting`·`IsWindowInteresting`).
/// 크로미움은 기록이 새 탭 페이지 하나뿐이고 고정되지 않은 탭을 거른다: 그런 탭 하나만 든 창을 닫아도 목록에 아무것도 생기지 않는다.
/// 새 탭·빈 탭이 아닌 주소를 한 번이라도 보인 탭(`Tab::visited`)은 지금 항목이 새 탭 페이지여도 기록이 둘 이상이다.
pub(crate) fn recorded_on_close(t: &crate::tabs::Tab) -> bool {
    t.pinned || t.visited
}

/// 복원이 열어 보려던 탭 하나.
pub(crate) struct Attempt {
    /// 만든 탭의 id(탭을 만들지 못했으면 없다).
    pub tid: Option<String>,
    pub tab: SavedTab,
    /// 동결 화면·자리표시 화면으로 열었다(진짜 페이지로 연 탭은 그 화면이 되지 않으므로 견주지 않는다).
    pub frozen_open: bool,
}

/// 복원이 연 탭이 지금 어떤 모습인가.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// 탭이 닫혔다(사용자가 닫았다).
    Gone,
    /// 동결 화면·자리표시 화면이 됐다: 지금 열린 탭으로서 세션에 적힌다.
    Landed,
    /// 진짜 페이지로 바뀌었다(사용자가 되살렸거나 다른 곳으로 이동했다): 지금 열린 탭으로서 세션에 적힌다.
    Moved,
    /// 아직 빈 탭이거나 동결 주소만 가리킨 채 화면이 되지 못했다(요청이 막혔다).
    Stuck,
}

/// 탭의 주소(없으면 탭이 없다)와 동결 여부로 복원이 연 탭의 모습을 가른다.
pub(crate) fn seen_as(base: &str, url: Option<&str>, frozen: bool) -> Seen {
    match url {
        None => Seen::Gone,
        Some(_) if frozen => Seen::Landed,
        Some(u) if restorable(u) && !frozen_url::is_frozen(base, u) => Seen::Moved,
        Some(_) => Seen::Stuck,
    }
}

/// 복원하지 못해 세션에 이어 적는 탭 하나.
#[derive(Clone)]
pub(crate) struct Carried {
    /// 복원이 만든 탭의 id(탭을 만들지 못했으면 없다). 이 탭이 동결 화면이 되거나, 쓰이거나, 닫히면 이 항목은 빠진다.
    pub tid: Option<String>,
    pub tab: SavedTab,
    previous: Option<u64>,
}

impl Carried {
    fn new(tid: Option<String>, tab: &SavedTab) -> Self {
        Self { tid, tab: SavedTab { active: false, ..tab.clone() }, previous: None }
    }
}

/// 복원하지 못한 탭: 탭을 만들지 못했거나, 동결 화면으로 열었는데 아직 그 화면이 되지 못한 채 남은 탭(`Seen::Stuck`).
/// 이 탭들은 사용자가 닫은 것이 아니므로 세션에 그대로 남기고, 복사본도 지우지 않는다.
/// 사용자가 그 사이에 되살리거나 이동하거나 닫은 탭(`Moved`·`Gone`)은 이제 그 탭 자체가 세션의 주인이므로 제외한다.
pub(crate) fn unrestored(attempts: &[Attempt], seen: impl Fn(&str) -> Seen) -> Vec<Carried> {
    attempts
        .iter()
        .filter(|a| match &a.tid {
            None => true,
            Some(tid) => a.frozen_open && seen(tid) == Seen::Stuck,
        })
        .map(|a| Carried::new(a.tid.clone(), &a.tab))
        .collect()
}

/// 탭 `tid`가 `seen`이 됐다: 더는 `Stuck`이 아니면 그 탭의 항목을 빼고, 뺀 항목들을 돌려준다.
pub(crate) fn settle(list: &mut Vec<Carried>, tid: &str, seen: Seen) -> Vec<Carried> {
    if seen == Seen::Stuck {
        return Vec::new();
    }
    let (gone, kept): (Vec<Carried>, Vec<Carried>) = std::mem::take(list).into_iter().partition(|c| c.tid.as_deref() == Some(tid));
    *list = kept;
    gone
}

/// 이어 적는 탭들의 복사본 id들.
pub(crate) fn carried_copies(list: &[Carried]) -> HashSet<String> {
    list.iter().filter_map(|c| c.tab.copy.clone()).collect()
}

/// 지금 열린 탭의 세션에, 복원하지 못한 탭을 마지막 창 끝에 덧붙인다(창이 없으면 새 창으로).
pub(crate) fn with_carried(mut s: SavedSession, carried: &[Carried]) -> SavedSession {
    if carried.is_empty() {
        return s;
    }
    if s.windows.is_empty() {
        s.windows.push(SavedWindow::default());
    }
    if let Some(w) = s.windows.last_mut() {
        w.tabs.extend(carried.iter().map(|c| c.tab.clone()));
    }
    s
}

/// 끝내기를 시작한 순간에 찍어 둔 세션(`held`, JSON)에, 그 뒤 새로 이어 적게 된 탭(`carried`)을 더한다. 이미 들어 있는 항목은 다시 더하지 않는다.
/// 들어 있는지는 복원이 "이미 열려 있다"고 보는 기준(`match_open`: 주소, 같은 주소는 하나씩만 짝)으로 가른다. 탭 전체가 같은지로 가르면 안 된다:
/// 이어 적는 탭은 비활성(`active: false`)으로 적히지만 찍어 둔 탭은 활성일 수 있어, 같은 주소인데도 달라 보여 다음 실행에 같은 탭이 둘 열린다.
/// 찍어 둔 것을 읽을 수 없으면 None(쓰지 않고 쥐고 있는다).
fn with_late_carried(held: &str, carried: &[Carried]) -> Option<String> {
    let s: SavedSession = serde_json::from_str(held).ok()?;
    let present: Vec<String> = s.windows.iter().flat_map(|w| w.tabs.iter().map(restore_key)).collect();
    let as_window = SavedWindow { tabs: carried.iter().map(|c| c.tab.clone()).collect(), ..Default::default() };
    let already = match_open(&[&as_window], &present);
    let late: Vec<Carried> = carried.iter().enumerate().filter(|(i, _)| !already.contains(&(0, *i))).map(|(_, c)| c.clone()).collect();
    serde_json::to_string(&with_carried(s, &late)).ok()
}

fn with_unopened(held: &str, old: &SavedSession) -> Option<String> {
    let tabs: Vec<_> = old.windows.iter().flat_map(|w| &w.tabs).map(|t| Carried::new(None, t)).collect();
    with_late_carried(held, &tabs)
}

/// 세션 파일을 읽는다. 옛 판의 평문 파일은 암호화해 다시 쓰고(키가 없으면 지운다), 열리지 않는 파일은 지우지 않고 `quarantine/`로 옮겨 쓰지 않는다(`archive::load_json`).
pub fn load(vault: &Vault, path: &Path) -> Option<SavedSession> {
    crate::archive::load_json(vault, path, LABEL)
}

/// 저장된 탭 중 이미 열려 있는 것(`(창 번호, 탭 번호)`). 열린 주소 하나는 저장된 탭 하나와만 짝이 된다(같은 주소의 저장된 탭이 둘이면 하나만 열려 있는 셈이다).
pub(crate) fn match_open(windows: &[&SavedWindow], open: &[String]) -> HashSet<(usize, usize)> {
    match_restore_pairs(windows, open, &[]).into_iter().map(|(saved, _)| saved).collect()
}

/// Opaque matching key shared by user sessions and agent workspaces. An ordinary
/// page and two different receipts can all have the same URL. Never navigate to it.
pub fn restore_key(t: &SavedTab) -> String {
    if t.post {
        format!("\0{}\0{}", t.copy.as_deref().unwrap_or_default(), t.url)
    } else {
        t.url.clone()
    }
}

fn match_restore_pairs(windows: &[&SavedWindow], open: &[String], ranks: &[usize]) -> Vec<((usize, usize), usize)> {
    if !windows.iter().any(|w| w.tabs.iter().any(|t| t.post)) {
        return match_open_pairs(windows, open, ranks);
    }
    let keys: Vec<_> = windows.iter().map(|w| SavedWindow {
        tabs: w.tabs.iter().map(|t| SavedTab { url: restore_key(t), ..Default::default() }).collect(),
        ..Default::default()
    }).collect();
    match_open_pairs(&keys.iter().collect::<Vec<_>>(), open, ranks)
}

/// `match_open`과 같되, 짝이 된 열린 주소의 자리(`open`의 몇 번째인지)도 함께 돌려준다: `((창 번호, 탭 번호), 열린 주소의 자리)`.
/// 이미 열려 있는 탭에 저장된 표시(재우지 않기)를 이어 줄 때 어느 열린 탭인지 알려면 이 짝이 필요하다.
///
/// 같은 주소가 여럿이어도 짝이 엇갈리지 않게 정해진 순서로 짝짓는다. `open`은 창 차례, 창 안의 탭 줄 자리 차례로 놓여 있어야 하고,
/// `open_window`는 그 열린 주소가 든 창의 차례다(저장된 창 번호와 같은 기준: 탭 표에 처음 나온 순서; 비어 있으면 창은 따지지 않는다).
/// 먼저 같은 창 차례끼리 앞에서부터 하나씩 짝짓고, 짝을 못 찾은 저장된 탭만 남은 열린 주소 중 앞에서부터 짝짓는다.
/// 그래서 같은 주소가 두 창에 하나씩 있어도 각 저장된 탭은 같은 창의 열린 탭과 짝이 된다.
pub(crate) fn match_open_pairs(windows: &[&SavedWindow], open: &[String], open_window: &[usize]) -> Vec<((usize, usize), usize)> {
    use std::collections::HashMap;

    if open.is_empty() {
        return Vec::new();
    }
    // Push in reverse so pop always takes the earliest eligible open tab.
    let mut used = vec![false; open.len()];
    let mut reserved = Vec::new();
    if !open_window.is_empty() {
        let mut local = HashMap::<(usize, &str), Vec<usize>>::new();
        for (i, (url, &wi)) in open.iter().zip(open_window).enumerate().rev() {
            local.entry((wi, url)).or_default().push(i);
        }
        for (wi, w) in windows.iter().enumerate() {
            for t in &w.tabs {
                let pick = local.get_mut(&(wi, t.url.as_str())).and_then(Vec::pop);
                if let Some(i) = pick {
                    used[i] = true;
                }
                reserved.push(pick);
            }
        }
    }

    // Only after every window has had first choice can unmatched tabs claim leftovers.
    let mut remaining = HashMap::<&str, Vec<usize>>::new();
    for (i, url) in open.iter().enumerate().rev() {
        if !used[i] {
            remaining.entry(url).or_default().push(i);
        }
    }
    let mut reserved = reserved.into_iter();
    let mut matched = Vec::new();
    for (wi, w) in windows.iter().enumerate() {
        for (ti, t) in w.tabs.iter().enumerate() {
            let pick = reserved.next().flatten().or_else(|| remaining.get_mut(t.url.as_str()).and_then(Vec::pop));
            if let Some(i) = pick {
                matched.push(((wi, ti), i));
            }
        }
    }
    matched
}

/// 복원이 시작 때 열려 있던 탭을 그대로 앞에 두는가: 빈 탭 하나뿐이면 아니다(되살린 탭이 그 자리를 대신한다).
/// 주소를 가진 탭이 있거나, 빈 탭이 둘 이상이면(시작 중에 사용자가 Cmd+T로 연 탭) 그 탭들이 앞에 남고 되살린 탭은 뒤에 열린다. 어느 쪽이든 복원은 건너뛰지 않는다.
pub(crate) fn keeps_start_tabs(open: usize, with_address: usize) -> bool {
    with_address > 0 || open > 1
}

/// 새 탭·빈 탭: 저장도, 복원 때 "건드리지 않은 시작 탭" 판단도 이 기준이다.
pub fn is_pristine(url: &str) -> bool {
    url.is_empty()
        || url == "about:blank"
        || url.starts_with("chrome://newtab")
        || url.starts_with("chrome://new-tab-page")
        || url.starts_with("chrome-untrusted://new-tab-page")
        || url.starts_with("chrome-search://")
}

/// 세션에 남길 주소인가(새 탭·개발자 도구·오류 화면은 제외).
pub fn restorable(url: &str) -> bool {
    !is_pristine(url) && !url.starts_with("devtools:") && !url.starts_with("chrome-untrusted:") && !url.starts_with("chrome-error:")
}

/// 복원할 때 이 탭을 열 주소. 활성 탭과 http가 아닌 주소(복사본으로 만들 수 없다)는 진짜 주소, 나머지는 동결 화면.
/// POST 결과였던 탭은 활성이었어도 저절로 GET으로 열지 않도록 누르면 여는 자리표시 화면으로 연다.
pub fn open_url(base: &str, t: &SavedTab, copy_on_disk: bool) -> String {
    if t.post && is_http(&t.url) {
        // 복사본이 디스크에 남아 있으면 그 복사본을 보여 준다(복사본은 정지 화면이라 다시 전송하지 않는다)
        return match &t.copy {
            Some(copy) if copy_on_disk => frozen_url::build_post(base, copy, &t.url, &t.title),
            _ => frozen_url::build_lazy_post(base, &new_id(), &t.url, &t.title),
        };
    }
    // "이 탭 재우지 않기"를 켜 둔 탭은 보고 있지 않아도 진짜 페이지로 연다: 얼리지 않기로 한 탭이 다시 켠 뒤 복사본이나 빈 자리표시 화면으로 시작하지 않게
    match (&t.copy, t.active || t.keep || !is_http(&t.url)) {
        (_, true) => t.url.clone(),
        (Some(copy), false) if copy_on_disk => frozen_url::build(base, copy, &t.url),
        _ => frozen_url::build_lazy(base, &new_id(), &t.url, &t.title),
    }
}

/// 복원이 진짜 페이지로 여는 탭이 돌아갈 자리: 세션에 적힌 바깥 위치와, 고른 복사본(`meta`)이 있으면 그 복사본이 적어 둔 안쪽 칸·멈춘 동영상 위치.
/// `history.state`는 뺀다: 탭을 만드는 순간 문서가 출발하므로 첫 스크립트보다 먼저 심을 수 없다. 돌려 놓을 것이 없으면 None.
pub(crate) fn live_target(t: &SavedTab, meta: Option<&Meta>) -> Option<(i64, i64, Fidelity)> {
    let (x, y) = t.scroll.unwrap_or((0, 0));
    let mut fid = meta.map(|m| Fidelity { state: None, ..m.fid.clone() }).unwrap_or_default();
    apply_readings(&mut fid, &t.pane_scroll);
    ((x, y) != (0, 0) || !fid.is_empty()).then_some((x, y, fid))
}

// None leaves the copy at its captured viewport. A visible POST receipt may have only an
// overlay (no usable tiles); a newer live scroll must not move that image into a blank gap.
fn frozen_reading(t: &SavedTab, meta: Option<&Meta>) -> Option<(i64, i64)> {
    let at = t.scroll?;
    let Some(m) = meta else { return (!t.post).then_some(at) };
    if (t.post || m.post) && !m.tiles.iter().any(|tile| tile.ok && (i64::from(tile.y)..i64::from(tile.y) + i64::from(tile.h)).contains(&at.1)) {
        return None;
    }
    (at != (m.scroll_x, m.scroll_y)).then_some(at)
}

/// `Page.getNavigationHistory` 결과를 저장할 기록으로 줄인다. `orig`는 항목 주소를 세션에 적을 (주소, 양식 전송 결과 표지)로 바꾼다(동결 화면은 원래 주소로,
/// 새 탭·오류 화면처럼 되살릴 수 없는 항목은 None으로 뺀다). 표지는 자리표시 화면·복사본 주소에 실린 POST 표지다: 되살린 기록의 POST 항목은
/// 크롬이 알려 주는 이동 종류(`form_submit`)가 아니라 자리표시 화면이므로, 이 표지로도 POST를 이어 가야 다음 저장에서 보호가 사라지지 않는다.
/// 현재 항목을 되살릴 수 없으면 기록을 적지 않는다(None). 상한(`HISTORY_CAP`)을 넘으면 현재 항목 앞쪽을 먼저 잘라 낸다.
pub(crate) fn history_of(h: &Value, orig: impl Fn(&str) -> Option<(String, bool)>) -> Option<(Vec<SavedNav>, usize)> {
    let entries = h.get("entries")?.as_array()?;
    let current = h.get("currentIndex")?.as_u64()? as usize;
    let mut out: Vec<SavedNav> = Vec::new();
    let mut index = None;
    for (i, e) in entries.iter().enumerate() {
        let Some((url, marked)) = e.get("url").and_then(Value::as_str).and_then(&orig) else { continue };
        // 자리표시 화면은 웹 주소만 되살릴 수 있다: 앱 화면(chrome:// 등)은 현재 항목일 때만 담는다
        if i != current && !is_http(&url) {
            continue;
        }
        let title = e.get("title").and_then(Value::as_str).unwrap_or("").to_string();
        let post = marked || e.get("transitionType").and_then(Value::as_str) == Some("form_submit");
        // 같은 주소가 잇달아 나오는 항목(동결 화면으로 바뀐 직후의 같은 문서)은 하나로 본다
        if i != current && out.last().is_some_and(|l| l.url == url && !post) {
            continue;
        }
        if i == current {
            index = Some(out.len());
        }
        out.push(SavedNav { url, title, post });
    }
    let mut index = index?;
    if out.len() > HISTORY_CAP {
        let start = index.saturating_sub(HISTORY_BEFORE).min(out.len() - HISTORY_CAP);
        out = out.split_off(start);
        out.truncate(HISTORY_CAP);
        index -= start;
    }
    Some((out, index))
}

/// 읽어 둔 기록(`h`, 현재 항목 `index`)이 탭의 지금 주소(`url`)보다 낡았을 때 기록을 버리지 않고 지금 주소에 맞춘다.
/// 마지막으로 읽은 뒤 이동이 있었는데 아직 다시 읽지 못한 경우다(종료가 시작될 때 등): 기록 전체를 버리면 그 탭의 뒤로 가기가 모두 사라진다.
/// - 현재 항목이 지금 주소와 같으면 그대로.
/// - 기록 안의 다른 항목이 지금 주소와 같으면(뒤로/앞으로 가기) 가장 가까운 그 항목이 현재다.
/// - 아니면 새로 이동한 것이다: 현재 항목 뒤의 앞으로 가기 항목을 버리고 지금 주소를 새 현재 항목으로 덧붙인다(`post`는 그 항목이 양식 전송 결과인가).
pub(crate) fn reconcile_history(h: &[SavedNav], index: usize, url: &str, title: &str, post: bool) -> (Vec<SavedNav>, usize) {
    if h.is_empty() {
        return (Vec::new(), 0);
    }
    let index = index.min(h.len() - 1);
    if h[index].url == url {
        return (h.to_vec(), index);
    }
    if let Some(j) = (0..h.len()).filter(|j| h[*j].url == url).min_by_key(|j| j.abs_diff(index)) {
        return (h.to_vec(), j);
    }
    let mut out: Vec<SavedNav> = h[..=index].to_vec();
    out.push(SavedNav { url: url.to_string(), title: title.to_string(), post });
    if out.len() > HISTORY_CAP {
        out.drain(..out.len() - HISTORY_CAP);
    }
    let last = out.len() - 1;
    (out, last)
}

impl SavedTab {
    /// 복원할 기록에서 현재 페이지의 위치. 기록이 맞지 않으면 현재 페이지만 연다.
    pub fn restore_index(&self) -> Option<usize> {
        (self.history.len() > 1 && self.history.get(self.index).is_some_and(|n| n.url == self.url)).then_some(self.index)
    }
}

/// 복원할 때 이 탭에 차례로 불러올 주소들과 그중 현재 항목의 자리. 현재 항목은 `current`(`open_url`이 정한 주소), 나머지는 네트워크를 거치지 않는 자리표시 화면이다.
/// 사용자가 그 항목으로 돌아가 보게 되는 순간 진짜 페이지가 된다(`Inner::on_loaded`). 기록이 없거나 현재 항목과 맞지 않으면 `current` 하나뿐이다.
pub(crate) fn restore_sequence(base: &str, t: &SavedTab, current: &str) -> (Vec<String>, usize) {
    if t.restore_index().is_none() {
        return (vec![current.to_string()], 0);
    }
    let urls = t
        .history
        .iter()
        .enumerate()
        .map(|(i, n)| match (i == t.index, n.post) {
            (true, _) => current.to_string(),
            (false, true) => frozen_url::build_lazy_post(base, &new_id(), &n.url, &n.title),
            (false, false) => frozen_url::build_lazy(base, &new_id(), &n.url, &n.title),
        })
        .collect();
    (urls, t.index)
}

/// 활성 표시와 상관없이 복사본·자리표시 화면으로 여는 주소(에이전트 작업공간 탭의 복원). 웹 주소가 아닌 탭은 그 주소로 연다.
pub fn lazy_url(base: &str, t: &SavedTab, copy_on_disk: bool) -> String {
    open_url(base, &SavedTab { active: false, ..t.clone() }, copy_on_disk)
}

/// 되살린 탭들에서 고정할 탭과 만들 그룹을 뽑는다. `made`는 (창 차례, 탭 차례, 탭 id). 고정한 탭은 그룹에 넣지 않는다(크롬이 허용하지 않는다).
/// 복원이 만든 탭 가운데 제 창이 아닌 창에 열린 것이 있으면, 그 저장된 창에서 만든 탭을 모두 저장된 차례대로 제 창의 끝으로 옮기는 묶음을 만든다.
/// 왜: `Target.createTarget`에는 창을 고르는 값이 없어서, 새 창을 만들지 않는 탭은 크로미움이 가장 최근에 활성이던 창에 연다. 복원하는 동안 다른 창이
/// 키 창이 되면(덮어 둔 시작 창을 보이기, 앱 활성화, 사용자가 다른 창을 누르기) 둘째 창의 탭이 첫 창 끝에 섞여 들어갔다(2026-11-25 사용자 제보:
/// 둘째 창 8개 중 가운데 3개가 첫 창 끝에 붙었다). 잘못 간 탭만 옮기면 그 탭이 제 창의 맨 끝으로 가 차례가 어긋나므로 그 창에서 만든 탭을 모두 옮긴다
/// (이미 제 창에 있는 탭은 자리만 다시 맞춰진다. 시작 때 있던 탭과 이미 열려 있던 탭은 건드리지 않고 그 앞에 남는다).
/// `homes[wi]`: 저장된 창 `wi`의 탭이 들어가야 할 창(모르면 None: 맞춰 보지 않는다). `landed`: 만든 탭이 처음 들어간 창(모르는 탭은 제 창에 든 것으로 본다).
/// `now`: 옮기기 직전에 다시 읽은, 탭이 지금 든 창. 처음 들어간 창에서 그 사이 다른 창으로 간 탭은 사용자가 옮긴 것이므로 옮기지 않고 둔다(지금 창을 모르는 탭도,
/// 닫혔을 수 있으니 둔다). 옮기는 탭 가운데 지금 제 창에 든 탭이 기준 탭(`anchors`)이다: 기준 탭이 없으면 제 창이 그대로인지 확인할 수 없으므로 그 창은 옮기지 않는다
/// (사용자가 기준 탭을 끌어 가서 제 창이 닫혔을 수 있다. 그때 남은 탭을 그 사용자가 끌어 간 창으로 옮기면 안 된다).
pub(crate) fn stray_moves(
    made: &[(usize, usize, String)],
    homes: &[Option<i64>],
    landed: &std::collections::HashMap<String, i64>,
    now: &std::collections::HashMap<String, i64>,
) -> Vec<crate::bridge::PlanMove> {
    let mut out = Vec::new();
    for (wi, home) in homes.iter().enumerate() {
        let Some(home) = *home else { continue };
        let mut mine: Vec<&(usize, usize, String)> = made.iter().filter(|(w, _, _)| *w == wi).collect();
        mine.sort_by_key(|(_, ti, _)| *ti);
        let stay: Vec<(&String, i64)> = mine
            .iter()
            .filter_map(|(_, _, id)| now.get(id).map(|w| (id, *w)))
            .filter(|(id, w)| *w == landed.get(*id).copied().unwrap_or(home))
            .collect();
        if !stay.iter().any(|(_, w)| *w != home) {
            continue;
        }
        let anchors: Vec<String> = stay.iter().filter(|(_, w)| *w == home).map(|(id, _)| (*id).clone()).collect();
        if anchors.is_empty() {
            crate::trace::log(format!("session restore: saved window {wi} has tabs in another window but none left in its own window; leaving them where they are"));
            continue;
        }
        out.push(crate::bridge::PlanMove { window: home, anchors, targets: stay.iter().map(|(id, _)| (*id).clone()).collect() });
    }
    out
}

pub(crate) fn restore_plan(windows: &[&SavedWindow], made: &[(usize, usize, String)]) -> crate::bridge::Plan {
    let tid = |wi: usize, ti: usize| made.iter().find(|(w, t, _)| *w == wi && *t == ti).map(|(_, _, id)| id.clone());
    let mut plan = crate::bridge::Plan::default();
    for (wi, w) in windows.iter().enumerate() {
        for (ti, t) in w.tabs.iter().enumerate() {
            if t.pinned {
                plan.pins.extend(tid(wi, ti));
            }
        }
        for (gi, g) in w.groups.iter().enumerate() {
            let targets: Vec<String> = w.tabs.iter().enumerate().filter(|(_, t)| t.group == Some(gi) && !t.pinned).filter_map(|(ti, _)| tid(wi, ti)).collect();
            if !targets.is_empty() {
                plan.groups.push(crate::bridge::PlanGroup::of(g, targets));
            }
        }
    }
    plan
}

/// 세션에 넣지 않는 탭인가: 표시된 탭(`Controller::keep_out_of_session`)이거나, 표시된 탭이 연 탭(몇 겹이든).
/// 에이전트가 팝업을 제 탭으로 올리기 전에 저장이 돌아도 빠지게 연 탭을 따라 올라간다.
pub(crate) fn kept_out(st: &crate::controller::State, t: &Tab) -> bool {
    let mut cur = Some(t);
    for _ in 0..32 {
        let Some(c) = cur else { return false };
        // 사용자가 가져간 탭(과 그 탭이 연 탭)은 사용자의 탭이다
        if st.user_taken.contains(&c.id) {
            return false;
        }
        if st.no_session.contains(&c.id) {
            return true;
        }
        cur = c.opener.as_deref().and_then(|o| st.tabs.get(o));
    }
    false
}

/// 사용자가 조종권을 쥔 작업공간의 탭(또는 그런 탭이 연 탭)인가(`State::user_held`).
pub(crate) fn held_by_user(st: &crate::controller::State, t: &Tab) -> bool {
    let mut cur = Some(t);
    for _ in 0..32 {
        let Some(c) = cur else { return false };
        if st.user_held.contains(&c.id) {
            return true;
        }
        cur = c.opener.as_deref().and_then(|o| st.tabs.get(o));
    }
    false
}

/// 닫을 때 이탈 확인 창을 사용자에게 맡기는 탭인가: 사용자 탭, 그리고 사용자가 조종권을 쥔 작업공간의 탭. 에이전트가 조작하는(숨은) 작업공간의 탭만 아니다.
pub(crate) fn asks_user(st: &crate::controller::State, t: &Tab) -> bool {
    !kept_out(st, t) || held_by_user(st, t)
}

/// 세션 파일에 적히는 탭인가: 시크릿 탭도, 세션에 넣지 않는 탭(`kept_out`)도 아니다.
/// 저장(`snapshot`)과 복원의 "이미 열려 있다" 판단이 같은 기준을 쓴다: 저장되지 않는 탭이 저장된 탭을 열린 것으로 치면 그 탭이 세션에서 영영 빠진다.
pub(crate) fn persists(st: &crate::controller::State, t: &Tab) -> bool {
    !st.private.contains(&t.id) && !kept_out(st, t)
}

/// 지금 열린 탭 중 세션에 적히는 탭.
fn persisted_tabs(st: &crate::controller::State) -> Vec<Tab> {
    st.tabs.list().into_iter().filter(|t| persists(st, t)).collect()
}

fn sleep(ms: u64) -> tokio::time::Sleep {
    tokio::time::sleep(Duration::from_millis(ms))
}

impl Inner {
    pub(crate) fn session_path(&self) -> PathBuf {
        self.settings().data_dir.join(FILE)
    }

    /// 탭 하나의 세션 항목(활성 표시는 호출하는 쪽이 정한다). 되살릴 수 없는 탭(새 탭·오류 화면)은 None. 잠금을 쥔 채 부른다.
    fn saved_tab(&self, st: &crate::controller::State, t: &Tab) -> Option<SavedTab> {
        let base = self.base();
        let frozen = st.frozen.get(&t.id);
        if let Some((page, _, original)) = st.interrupted_history.get(&t.id)
            && frozen.is_some_and(|f| f.lazy && &f.copy == page)
            && frozen_url::parse(base, &t.url).is_some_and(|p| &p.id == page) {
            return Some(SavedTab { active: false, pinned: t.pinned, keep: t.keep, group: None, ..original.clone() });
        }
        let url = if frozen.is_some() { self.orig_url_locked(st, &t.id, &t.url) } else { t.url.clone() };
        if !restorable(&url) || frozen_url::is_frozen(base, &url) {
            return None;
        }
        let meta = frozen.and_then(|f| self.store.meta(&f.copy));
        // 동결 탭은 사용자가 복사본을 옮겨 읽던 자리(`seen`), 읽던 자리로 다시 연 복사본·자리표시의 그 자리(`resume`), 없으면 동결 때의 자리.
        // 살아 있는 탭은 마지막으로 본 자리(`probes`). 저장 위치로 맞추는 중이면(되살렸거나 복원이 연 지 얼마 안 됐다) 그 자리다: 아직 불러오는 중이라 맨 위에 있을 수 있다
        let reading = frozen.and_then(|f| f.seen.or(f.resume));
        let scroll = match &meta {
            Some(m) => Some(reading.unwrap_or((m.scroll_x, m.scroll_y))),
            None if frozen.is_none() && st.restore.contains_key(&t.id) => st.restore.get(&t.id).map(|r| (r.x, r.y)),
            None => reading.or_else(|| st.probes.get(&t.id).filter(|p| p.0 == url).map(|p| (p.1, p.2))),
        };
        // 동결 탭의 탭 제목은 로드 중이면 주소로 보일 수 있다: 복사본에 적어 둔 제목을 우선한다
        let title = meta.as_ref().map(|m| m.title.clone()).filter(|x| !x.is_empty()).unwrap_or_else(|| t.title.clone());
        let title = if frozen_url::is_frozen(base, &title) { String::new() } else { title };
        let copy_post = meta.as_ref().is_some_and(|m| m.post);
        let copy = meta.map(|m| m.id);
        // POST 결과: 살아 있는 탭은 지금 문서가 POST로 받은 것인지, 자리표시 탭은 주소의 표지로, 복사본 탭은 복사본에 적어 둔 표지로 안다
        let post = match frozen {
            Some(_) => copy_post || frozen_url::parse(base, &t.url).is_some_and(|p| p.post),
            None => crate::doc::is_post_now(st, &t.id),
        };
        // 살아 있는 POST 결과 탭은 미리 떠 둔 복사본을 쓴다(다시 켰을 때 안내 글만 있는 자리표시 화면이 되지 않게). 지금 문서의 것일 때만
        let copy = copy.or_else(|| {
            let p = st.post_copies.get(&t.id)?;
            (post && frozen.is_none() && st.cur_loader.get(&t.id) == Some(&p.loader)).then(|| p.copy.clone())
        });
        // 뒤로/앞으로 가기 기록: 읽어 둔 기록이 이 탭의 지금 주소보다 낡았으면 버리지 않고 지금 주소에 맞춘다(`reconcile_history`). 항목이 하나뿐이면 적지 않는다
        let (history, index) = match st.history.get(&t.id) {
            Some((h, i)) => match reconcile_history(h, *i, &url, &title, post) {
                (h, i) if h.len() > 1 => (h, i),
                _ => (Vec::new(), 0),
            },
            None => (Vec::new(), 0),
        };
        let pane_scroll = frozen.and_then(|f| self.session.pane_readings.lock().unwrap().get(&(t.id.clone(), f.copy.clone())).cloned()).unwrap_or_default();
        Some(SavedTab { url, title, copy, active: false, pinned: t.pinned, keep: t.keep, scroll, pane_scroll, post, history, index, group: None })
    }

    /// 지금 열린 탭을 창별·탭 줄 순서대로 정리한다.
    pub(crate) fn snapshot(&self) -> SavedSession {
        self.snapshot_tracking(None)
    }

    fn snapshot_tracking(&self, accounted: Option<&mut HashSet<String>>) -> SavedSession {
        self.snapshot_locked(&self.st.lock().unwrap(), accounted)
    }

    fn snapshot_locked(&self, st: &crate::controller::State, mut accounted: Option<&mut HashSet<String>>) -> SavedSession {
        if let Some(ids) = &mut accounted {
            ids.extend(st.recently_gone.keys().cloned());
            ids.extend(st.closed_tabs.iter().cloned());
            ids.extend(st.renamed.iter().map(|(old, _)| old.clone()));
        }
        let list = st.tabs.list();
        let mut window_ids: Vec<i64> = Vec::new();
        for t in &list {
            if !window_ids.contains(&t.window_id) {
                window_ids.push(t.window_id);
            }
        }
        let mut windows = Vec::new();
        for w in window_ids {
            let mut tabs: Vec<(usize, &Tab)> = list.iter().enumerate().filter(|(_, t)| t.window_id == w).collect();
            tabs.sort_by_key(|(i, t)| (t.strip.unwrap_or(i64::MAX), *i));
            let mut saved: Vec<(SavedTab, bool, u64, &Tab)> = Vec::new();
            for (_, t) in tabs {
                // 시크릿 창의 탭과 에이전트 작업공간의 탭은 세션 파일에 남기지 않는다
                if !persists(&st, t) {
                    continue;
                }
                if let Some(tab) = self.saved_tab(&st, t) {
                    if let Some(ids) = &mut accounted {
                        ids.insert(t.id.clone());
                    }
                    saved.push((tab, t.visible, t.last_active, t));
                }
            }
            if saved.is_empty() {
                continue;
            }
            // 활성 탭: 창에서 보이는 탭, 없으면 가장 최근에 쓴 탭
            let active = saved.iter().position(|(_, visible, _, _)| *visible).or_else(|| (0..saved.len()).max_by_key(|i| saved[*i].2)).unwrap_or(0);
            saved[active].0.active = true;
            // 탭 그룹(확장 다리가 알려 준 것)
            let refs: Vec<&Tab> = saved.iter().map(|s| s.3).collect();
            let (groups, per_tab) = Inner::groups_of_window(&st, &refs);
            for (s, g) in saved.iter_mut().zip(per_tab) {
                s.0.group = g;
            }
            let bounds = st.win_bounds.get(&w).cloned();
            windows.push(SavedWindow { tabs: saved.into_iter().map(|(t, _, _, _)| t).collect(), groups, bounds });
        }
        with_carried(SavedSession { windows }, &self.carried.lock().unwrap())
    }

    pub(crate) fn archive_interrupted(&self) -> bool {
        self.quit_pending.load(Ordering::SeqCst) || self.session.is_closed()
    }

    pub(crate) async fn commit_archive_reopen(&self, id: &str, url: &str, entry: &crate::archive::Entry, rebuilt: bool) -> Result<()> {
        use crate::error::other;
        if self.archive_interrupted() {
            return Err(other("archive: shutdown in progress"));
        }
        if !self.settings().restore_session {
            return Ok(());
        }
        let expected = frozen_url::parse(self.base(), url);
        let requested = url::Url::parse(url).ok().filter(|_| is_http(url));
        let matches_request = |u: &str| u == url || requested.as_ref().is_some_and(|r| url::Url::parse(u).as_ref() == Ok(r));
        let landed = |st: &crate::controller::State, redirect: Option<&(String, String)>| {
            let Some(t) = st.tabs.get(id).filter(|t| persists(st, t)) else { return false };
            let Some(saved) = self.saved_tab(st, t) else { return false };
            match &expected {
                Some(page) => saved.post && st.frozen.get(id).is_some_and(|f| f.copy == page.id)
                    && (page.lazy || saved.copy.as_ref() == Some(&page.id)),
                None => matches_request(&saved.url) || redirect.is_some_and(|(session, dest)| {
                    st.session_of_tab.get(id) == Some(session) && !saved.post && &t.url == dest && &saved.url == dest
                }),
            }
        };
        let end = Instant::now() + Duration::from_secs(5);
        let mut redirect = None;
        while !landed(&self.st.lock().unwrap(), redirect.as_ref()) {
            if self.archive_interrupted() || Instant::now() >= end {
                return Err(other("archive: replacement tab did not land"));
            }
            // A similar host or path is not evidence of a redirect. Verify the original
            // request on this target's current history entry, never a sibling or a past entry.
            if requested.is_some() && expected.is_none() && !entry.post {
                let candidate = {
                    let st = self.st.lock().unwrap();
                    st.tabs.get(id).filter(|t| persists(&st, t) && is_http(&t.url) && !frozen_url::is_frozen(self.base(), &t.url))
                        .and_then(|t| Some((st.session_of_tab.get(id)?.clone(), t.url.clone())))
                };
                if let Some((session, dest)) = candidate {
                    let history = self.cdp.page(&session, "Page.getNavigationHistory", json!({}));
                    let Ok(Ok(h)) = tokio::time::timeout(end.saturating_duration_since(Instant::now()), history).await else {
                        return Err(other("archive: cannot verify redirect"));
                    };
                    let current = h["currentIndex"].as_u64().and_then(|i| h["entries"].get(i as usize));
                    if !current.is_some_and(|e| e["url"] == dest && e["userTypedURL"].as_str().is_some_and(matches_request)) {
                        return Err(other("archive: unverified redirect"));
                    }
                    redirect = Some((session, dest));
                    break;
                }
            }
            sleep(50).await;
        }
        // Serialize with finish_session. Check the exact target, not another tab
        // at the same URL, under the lock used to capture the replacement.
        let mut last = self.session.last.lock().unwrap();
        if self.archive_interrupted() || !self.session_ready.load(Ordering::SeqCst) {
            return Err(other("archive: session unavailable"));
        }
        let snapshot = {
            let mut st = self.st.lock().unwrap();
            if !landed(&st, redirect.as_ref()) {
                return Err(other("archive: replacement tab changed"));
            }
            if rebuilt {
                let mut history = entry.history.clone();
                if expected.is_none() {
                    if let (Some(current), Some(t)) = (history.get_mut(entry.index), st.tabs.get(id)) {
                        current.url = t.url.clone();
                    }
                }
                st.history.insert(id.to_owned(), (history, entry.index));
            }
            self.snapshot_locked(&st, None)
        };
        let json = serde_json::to_string(&snapshot)?;
        if !self.session.write_file(self.store.vault(), &self.session_path(), &json)? {
            return Err(other("archive: session not saved"));
        }
        *last = json;
        Ok(())
    }

    /// 주어진 탭들의 세션 항목(`Controller::capture_tabs`). 세션에 넣지 않는 탭도 만들고, 되살릴 수 없는 탭은 건너뛴다.
    pub(crate) fn capture_tabs(&self, ids: &[String]) -> Vec<SavedTab> {
        let st = self.st.lock().unwrap();
        ids.iter().filter_map(|id| st.tabs.get(id)).filter_map(|t| self.saved_tab(&st, t).map(|s| SavedTab { active: t.visible, ..s })).collect()
    }

    /// 바뀐 것이 있으면 세션 파일을 쓴다. 복원이 끝나기 전, 앱이 끝나는 중, 세션을 쓰지 않는 설정이면 건너뛴다.
    /// 잠금을 잡은 뒤에 현재 탭을 찍고 끝나는 중인지 다시 본다: 마지막 저장(`finish_session`)이 먼저 끝났다면 이 저장은 쓰지 않는다.
    pub(crate) fn save_session(&self) {
        if !self.settings().restore_session || !self.session_ready.load(Ordering::SeqCst) {
            return;
        }
        self.session.save(self.store.vault(), &self.session_path(), || self.snapshot_json());
    }

    /// 주기 작업의 저장: 탭을 열고 닫고 옮긴 것은 곧바로, 스크롤 자리·창 위치만 바뀐 것은 모아서 쓴다(`SessionSink::save_batched`).
    pub(crate) fn save_session_batched(&self) {
        if !self.settings().restore_session || !self.session_ready.load(Ordering::SeqCst) {
            return;
        }
        self.session.save_batched(self.store.vault(), &self.session_path(), crate::util::now_ms(), || {
            let mut minor = self.saved_snapshot()?;
            let json = serde_json::to_string(&minor).ok()?;
            for w in &mut minor.windows {
                w.bounds = None;
                for t in &mut w.tabs {
                    t.scroll = None;
                    t.pane_scroll.clear();
                }
            }
            Some((json, serde_json::to_string(&minor).ok()?))
        });
    }

    /// 세션 파일에 쓸 내용. 일반 탭이 하나도 없으면(사용자가 모든 창을 닫았다) None이라 쓰지 않는다: 파일에는 닫기 직전의 마지막 창이 남는다.
    /// 크롬도 그렇다: 마지막 창을 닫고 앱을 끝내면(맥에서는 창을 닫아도 앱이 남는다) 다음 실행이 그 창을 되살리고, 새 창을 열면 그 창의 탭으로 바뀐다.
    /// 시크릿 탭·에이전트 탭만 남은 것은 창이 없는 것으로 본다. 되살리지 못한 탭을 이어 쓰는 중이면(`carried`) 그 탭이 있으므로 쓴다.
    fn snapshot_json(&self) -> Option<String> {
        serde_json::to_string(&self.saved_snapshot()?).ok()
    }

    /// `snapshot_json`이 쓸 세션(쓰지 않을 때는 None).
    fn saved_snapshot(&self) -> Option<SavedSession> {
        if persisted_tabs(&self.st.lock().unwrap()).is_empty() && self.carried.lock().unwrap().is_empty() {
            return None;
        }
        Some(self.snapshot())
    }

    /// 앱을 끝내려 한다: 마지막 저장(`finish_session`) 전에 세션에 적을 것을 지금 값으로 맞춘다. 주기 작업은 1초 간격이라 끝내기 직전의 이동·창 이동·탭 그룹 변경이
    /// 아직 읽히지 않았을 수 있다. 탭 줄 자리·창 소속·제목, 그리고 뒤로/앞으로 가기 기록·창 위치·핀과 탭 그룹(확장 다리)을 함께 읽는다(최대 `wait_ms`: 늦은 것은 읽어 둔 값을 쓴다).
    /// 이미 끝나는 중이거나 세션을 쓰지 않는 설정이면 하지 않는다: 닫히는 창에서 확장을 부르면 앱이 끝나는 것을 막을 수 있다.
    pub(crate) async fn refresh_for_quit(self: &Arc<Self>, wait_ms: u64) {
        if !self.settings().restore_session || !self.session_ready.load(Ordering::SeqCst) || self.session.is_closed() {
            return;
        }
        let all = async {
            // 창 소속은 탭 줄 자리를 읽은 뒤에 모든 탭을 본다(자리가 바뀐 탭이 창 확인 대상으로 적히는 것이 `refresh_pins`가 끝난 뒤이고, 돌아가며 몇 개만 보면
            // 다른 창으로 옮긴 탭이 낡은 창에 남은 채 저장된다). 옮겨 간 탭의 탭 줄 자리는 창을 맞추면서 비워지므로 자리를 한 번 더 읽는다
            let windows = async {
                self.refresh_pins().await;
                self.refresh_windows_all().await;
                self.refresh_pins().await;
            };
            let _ = tokio::join!(windows, self.refresh_titles());
            // (보이는 동결 탭에서 읽던 자리와 살아 있는 탭의 스크롤 자리도: 주기 작업이 1초 전에 본 자리 뒤에 더 옮겼을 수 있다)
            let _ = tokio::join!(self.refresh_history_up_to(usize::MAX), self.refresh_bounds(), self.refresh_bridge(), self.reading_tick(), self.refresh_live_scroll());
            // 앱이 뒤에 있으면 화면 주기 작업이 드물게 돌아, 자리 잡은 POST 결과 탭의 복사본을 아직 뜨지 않았을 수 있다: 한 번 떠 둔다(세션이 그 복사본을 쓴다).
            // 위의 값을 다 읽은 뒤에 한다: 한도 시간에 잘려도 읽은 값은 남는다. 한 번에 한 탭만 뜨므로(에이전트 작업 탭이 먼저 잡힐 수 있다) 몇 번 돈다
            for _ in 0..3 {
                self.post_copy_tick().await;
            }
        };
        if tokio::time::timeout(Duration::from_millis(wait_ms), all).await.is_err() {
            crate::trace::log("quit: the session state could not be refreshed in time; the last read values are saved");
        }
    }

    /// 끝내기 직전에 세션에 적히는 살아 있는 탭의 스크롤 자리를 모두 다시 읽는다(`probes`, `saved_tab`이 쓴다). 주기 작업은 보이는 탭만 1초마다 읽어,
    /// 끝내기 직전에 옮긴 자리가 빠지고, 이번 실행에 한 번도 보지 않은 살아 있는 탭(복원이 저장 위치로 연 재우지 않기 탭)은 자리가 아예 적히지 않았다.
    async fn refresh_live_scroll(&self) {
        let live: Vec<(String, String)> = {
            let st = self.st.lock().unwrap();
            persisted_tabs(&st)
                .into_iter()
                .filter(|t| t.attached && is_http(&t.url) && !st.frozen.contains_key(&t.id))
                .filter_map(|t| Some((t.id.clone(), st.session_of_tab.get(&t.id)?.clone())))
                .collect()
        };
        let reads = live.iter().map(|(id, session)| async move {
            let Ok(Ok(m)) = tokio::time::timeout(Duration::from_secs(1), crate::page::metrics(&self.cdp, session, id)).await else { return };
            if frozen_url::is_frozen(self.base(), &m.href) {
                return;
            }
            let mut st = self.st.lock().unwrap();
            if !st.frozen.contains_key(id) {
                st.probes.insert(id.clone(), (m.href, m.x, m.y, m.vw));
            }
        });
        futures_util::future::join_all(reads).await;
    }

    /// 앱이 끝난다(또는 마지막 창이 닫혔다): 지금 탭을 마지막으로 한 번 저장하고 이후의 저장은 막는다.
    /// 복원이 끝나지 않았거나 세션을 쓰지 않는 설정이면 쓰지 않고 막기만 한다.
    pub(crate) fn finish_session(&self) {
        let restore = self.settings().restore_session;
        // 키를 늦게 받아 옛 세션을 합치는 중(`vault_unlocked`)이면 저장 허용(`session_ready`)이 내려가 있어도 복원은 이미 돌았다: 끝내기 시작 순간의 모습을 쥔다
        self.session.finish_with(self.store.vault(), &self.session_path(), |merging| {
            if !restore || !(merging || self.session_ready.load(Ordering::SeqCst)) {
                return None;
            }
            if merging {
                if let Some(ids) = self.session.quit_targets.lock().unwrap().as_mut() {
                    ids.clear();
                    return serde_json::to_string(&self.snapshot_tracking(Some(ids))).ok();
                }
            }
            self.snapshot_json()
        });
    }

    /// 마지막 저장이 쓰기 오류로 실패해 쥔 세션(끝내기를 시작한 순간의 모습)을 다시 써 본다. 지금 열린 탭을 다시 찍지 않는다: 그 뒤 닫힌 탭이 빠져 있다.
    /// 이제 디스크에 있으면(또는 쓸 것이 없으면) true.
    pub(crate) fn retry_final_session(&self) -> bool {
        if !self.session.write_failed() {
            return true;
        }
        self.session.write_closed(self.store.vault(), &self.session_path(), |held| held.map(str::to_owned))
    }

    /// 앱이 끝난다: 에이전트 탭(세션에 넣지 않는 탭)을 CDP로 닫는다. `Target.closeTarget`은 이탈 확인(beforeunload) 없이 닫는다.
    /// 앱이 브라우저 창을 닫을 때 이 탭이 이탈 확인 창을 띄우면, 그 창은 화면 밖 작업공간 창에 떠서 답할 사람이 없고 창이 닫히지 않아 앱이 끝나지 않는다.
    /// 사용자 탭은 건드리지 않는다(사용자가 확인 창에 답하고 종료를 취소할 수 있다). 사용자가 조종권을 쥔 작업공간의 탭도 같다(`asks_user`):
    /// 그 창은 사용자 앞에 있고 사용자가 입력하던 것이 있을 수 있으므로, 앱이 사용자 탭처럼 크로미움의 방식으로 닫아 확인 창을 사용자에게 맡긴다.
    /// 기록을 지우고 닫는 길(`quiet_close`)은 쓰지 않는다: 앱이 끝내기 직전의 닫은 탭 목록을 복사해 두고 다음 시작 때 되돌리므로(`app/src/exitmark.rs`)
    /// 여기서 닫은 탭은 목록에 남지 않는다. 끝내는 동안에는 이동·기록 지우기 같은 CDP 호출을 늘리지 않는다.
    pub(crate) fn close_agent_tabs(self: &Arc<Self>) {
        let ids: Vec<String> = {
            let st = self.st.lock().unwrap();
            st.tabs.list().iter().filter(|t| !asks_user(&st, t)).map(|t| t.id.clone()).collect()
        };
        for id in ids {
            let cdp = self.cdp.clone();
            self.rt.spawn(async move {
                let _ = cdp.browser("Target.closeTarget", json!({ "targetId": id })).await;
            });
        }
        // 확장 다리의 DevTools 세션도 놓는다: 창이 닫히는 동안 서비스 워커에 붙어 있으면 앱이 끝나는 것을 가로막을 수 있다(닫힌 뒤 다시 붙지 않는다: 주기 작업이 쉰다)
        // 붙는 중이던 세션도 놓치지 않는다: 붙는 쪽이 기다린 뒤 끝나는 중임을 보고 스스로 뗀다(`bridge_session`)
        self.detach_bridge_in_background();
    }

    /// 앱을 끝내려 할 때 닫기를 막고 이탈 확인 창을 띄울 사용자 탭(대상 id, 탭을 연 순서)을 미리 가려낸다(최대 `wait_ms`: 늦은 탭은 없다고 본다).
    /// 크롬은 모든 창의 확인을 끝낸 뒤에야 창을 닫는다. 앱이 창을 가리지 않고 한꺼번에 닫으면 확인 창이 뜬 탭 하나만 남은 채 다른 창은 모두 사라지고,
    /// 사용자가 "머물기"를 눌러도 되돌릴 수 없다. 이 목록의 탭을 먼저 하나씩 닫아 보게 하려는 것이다(`app/src/quit.rs`).
    /// 동결 화면·시작 전·에이전트가 조작하는 작업공간의 탭은 확인 창을 띄우지 못하거나 띄워도 답할 사람이 따로 있으므로 보지 않는다.
    /// 사용자가 조종권을 쥔 작업공간의 탭은 사용자 탭처럼 본다(`asks_user`): 사용자가 그 창에서 입력하던 것을 확인 없이 잃지 않게 한다.
    pub(crate) async fn unload_prompt_tabs(&self, wait_ms: u64) -> Vec<String> {
        let candidates: Vec<String> = {
            let st = self.st.lock().unwrap();
            st.tabs.list().iter().filter(|t| asks_user(&st, t)).map(|t| t.id.clone()).collect()
        };
        self.leave_prompt_tabs(&candidates, wait_ms).await
    }

    /// `ids` 가운데 닫으려 하면 이탈 확인 창을 띄울 것 같은 탭(`ids`의 차례대로, 최대 `wait_ms`: 늦은 탭은 없다고 본다).
    /// 동결 화면·시작 전·세션이 없는 탭(크로미움이 버린 탭 등)은 확인 창을 띄우지 못하므로 보지 않는다.
    /// 붙음 표시(`attached`)는 보지 않는다: 붙이기의 맨 끝에 서므로, 붙는 데 몇 초 걸리는 새 탭은 페이지가 떠서 사용자가 누르고 글을 친 뒤에도 한동안 붙지 않은 탭이다.
    /// 세션은 붙이기를 시작할 때 적히고(`prepare`) 그때부터 페이지에 물을 수 있다.
    pub(crate) async fn leave_prompt_tabs(&self, ids: &[String], wait_ms: u64) -> Vec<String> {
        let base = self.base().to_string();
        let candidates: Vec<(String, String)> = {
            let st = self.st.lock().unwrap();
            ids.iter()
                .filter_map(|id| st.tabs.get(id))
                .filter(|t| is_http(&t.url) && !frozen_url::is_frozen(&base, &t.url))
                .filter_map(|t| st.session_of_tab.get(&t.id).map(|s| (t.id.clone(), s.clone())))
                .collect()
        };
        let found = Arc::new(Mutex::new(HashSet::<String>::new()));
        let probes = candidates.iter().map(|(id, sess)| {
            let (cdp, found, id, sess) = (self.cdp.clone(), found.clone(), id.clone(), sess.clone());
            async move {
                if crate::page::will_prompt_on_close(&cdp, &sess).await {
                    found.lock().unwrap().insert(id);
                }
            }
        });
        let _ = tokio::time::timeout(Duration::from_millis(wait_ms), futures_util::future::join_all(probes)).await;
        let found = found.lock().unwrap();
        candidates.into_iter().map(|(id, _)| id).filter(|id| found.contains(id)).collect()
    }

    /// 지금 이탈 확인 창이 떠 있는 사용자 탭(사용자가 조종권을 쥔 작업공간의 탭도, 대상 id). 앱을 끝내는 중이라면 이 탭이 사용자가 답해야 할 탭이다.
    pub(crate) fn open_unload_prompts(&self) -> Vec<String> {
        let st = self.st.lock().unwrap();
        let mut ids: Vec<String> =
            st.unload_dialogs.iter().filter_map(|sess| st.tab_of_session.get(sess)).filter(|id| st.tabs.get(id).is_some_and(|t| asks_user(&st, t))).cloned().collect();
        ids.sort();
        ids
    }

    /// 탭이 닫히는 등 바로 저장하고 싶을 때: 짧게 모아서(디바운스) 한 번 저장한다.
    pub(crate) fn request_save(self: &Arc<Self>) {
        if self.save_queued.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            sleep(SAVE_DEBOUNCE_MS).await;
            me.save_queued.store(false, Ordering::SeqCst);
            me.save_session();
        });
    }

    /// 종료 시도가 끝나지 않고 취소됐다(이탈 확인 창에서 취소): 저장과 복사본 정리를 다시 시작한다.
    /// 시도하는 동안 닫힌 탭은 세션에서 빠지고, 그때 남겨 둔 복사본은 정리한다. 다음 종료는 그때의 탭을 다시 저장한다.
    pub(crate) fn cancel_shutdown(&self) {
        if !self.session.reopen() {
            return;
        }
        crate::trace::log("shutdown cancelled: session saving resumed");
        self.save_session();
        self.gc_copies();
    }

    pub(crate) async fn restore_session(self: &Arc<Self>) {
        let _turn = self.session.restore_turn.lock().await;
        if !self.settings().restore_session {
            return;
        }
        let startup = self.startup.lock().unwrap().clone();
        let saved = {
            let _last = self.session.last.lock().unwrap();
            // retry_held can publish the key outside restore_turn, even during this read.
            // Only vault_unlocked can restore against the migrated copy index in that case.
            let vault = self.store.vault();
            let discarded = self.session.discard_session.load(Ordering::SeqCst);
            let saved = if discarded || vault.writes_held() { None } else { load(vault, &self.session_path()).filter(|_| !vault.writes_held()) };
            self.session.awaiting_unlock.store(!discarded && saved.is_none(), Ordering::SeqCst);
            saved
        };
        match startup {
            Startup::Last => {
                // 지난 세션을 이어서 연다. 시작 설정이 바뀌기 전에 남겨 둔 지난 세션(`session-prev.json`)은 지우지 않는다:
                // 사용자가 "이전 세션 복원"으로 다시 열 수 있다(`restore_previous_session`). 지우는 것은 그 세션을 되살렸을 때와 데이터 지우기뿐이다
                if let Some(saved) = saved {
                    self.restore_saved(&saved).await;
                }
            }
            other => {
                // 새 탭 페이지·특정 페이지로 시작한다: 저장된 세션은 되살리지 않되 지우지도 않는다(곧 새로 저장되는 세션이 파일을 덮어쓰므로 따로 남긴다)
                if let Some(saved) = saved.filter(|s| s.windows.iter().any(|w| !w.tabs.is_empty())) {
                    self.keep_previous(&saved);
                }
                if let Startup::Urls(urls) = other {
                    self.open_startup_urls(&urls).await;
                }
                crate::trace::log("session restore skipped: the browser starts on the new tab page or on chosen pages");
            }
        }
        // 이제부터는 열린 탭이 쓰지 않는 복사본이 옛 것이다. 단 복원하지 못한 탭의 복사본은 그 탭이 세션에 남아 있으므로(`carried`) 지우지 않고,
        // 되살리지 않고 남겨 둔 지난 세션의 복사본도 지우지 않는다
        {
            let mut kept = carried_copies(&self.carried.lock().unwrap());
            kept.extend(self.prev_copies());
            let mut pending = self.pending.lock().unwrap();
            pending.clear();
            pending.extend(kept);
        }
        self.gc_copies();
        self.session_ready.store(true, Ordering::SeqCst);
        self.save_session();
    }

    /// 키를 늦게 받았을 때 처음에 열지 못한 지난 실행의 세션을 읽어 둔다(`Controller::vault_unlocked`의 첫 단계: 쓰기가 열리기 전에 읽는다).
    /// 이 세션과 남겨 둔 지난 세션이 쓰는 복사본은 지금부터 지우지 않는다(`pending`). 세션을 쓰지 않는 설정이거나 파일이 없으면 None.
    pub(crate) fn load_old_session(self: &Arc<Self>) -> Option<SavedSession> {
        if !self.settings().restore_session {
            return None;
        }
        let _last = self.session.last.lock().unwrap();
        let saved = if self.session.discard_session.load(Ordering::SeqCst) { None } else { load(self.store.vault(), &self.session_path()) };
        let prev = self.prev_copies();
        let mut pending = self.pending.lock().unwrap();
        if let Some(s) = &saved {
            pending.extend(s.copies());
        }
        pending.extend(prev);
        // The vault is already readable. If startup has not read it yet, it will read the
        // same file after profile confirmation; do not race it with a second restore.
        let saved = saved.filter(|_| self.session.awaiting_unlock.swap(false, Ordering::SeqCst))?;
        if matches!(*self.startup.lock().unwrap(), Startup::Last) {
            return Some(saved);
        }
        // Queue the backup before releasing vault writes, even if shutdown has begun.
        if saved.windows.iter().any(|w| !w.tabs.is_empty()) {
            self.session.backup.lock().unwrap().pending = Some((saved, Arc::downgrade(self)));
        }
        None
    }

    /// 키를 늦게 받았다: `load_old_session`으로 읽어 둔 지난 실행의 세션을 지금 열린 탭과 합쳐 되살린다(시작 설정을 따른다). 쓰기는 이미 열려 있다.
    /// 앱이 끝나는 중(`SessionSink::is_closed`)이면 탭을 새로 열지 않고, 지금 열린 탭이 아닌 옛 탭을 세션에 이어 적어 둔다(`carried`):
    /// 마지막 저장은 이미 거절당했으므로 여기서 끝을 쓴다(`save_after_unlock`).
    /// 호출한 쪽(`Controller::vault_unlocked`)이 합치기 시작 전에 저장을 쉬게 해 두었다(`session_ready`가 거짓): 쓰기를 연 뒤 되살리기가 끝나기 전에
    /// 자동 저장이 돌아 옛 세션을 덮어쓰는 틈을 없애려는 것이다. 합치기가 모두 끝난 여기서 `was_ready`(합치기 전에 저장이 허용돼 있었는가)를 되돌린다.
    pub(crate) async fn late_restore(self: &Arc<Self>, saved: Option<SavedSession>, was_ready: bool) -> bool {
        let mut unopened = None;
        if let Some(saved) = &saved {
            let startup = self.startup.lock().unwrap().clone();
            match startup {
                Startup::Last if self.session.is_closed() => {
                    self.carry_unopened(saved);
                    unopened = Some(saved);
                }
                Startup::Last => self.restore_saved(saved).await,
                _ => self.keep_previous(saved),
            }
        } else {
            // Even with no open regular tabs (and hence no snapshot), publish a queued backup.
            let _last = self.session.last.lock().unwrap();
            if let Err(e) = self.session.flush_backup(self.store.vault(), &self.session_path()) {
                crate::trace::log(format!("cannot keep the previous session aside: {e}"));
            }
        }
        let saved_ok = self.save_after_unlock(was_ready, unopened);
        // 키를 받기 전에는 보이지 않던 디스크의 옛 복사본 중 쓰이지 않는 것을 최근 복사본으로 넘긴다
        self.gc_copies();
        saved_ok
    }

    /// 키는 받았는데 메모리에만 있는 복사본을 디스크로 옮기지 못한 채 남았다면 다시 옮겨 본다. 지금 모두 디스크에 있으면 true.
    /// 입출력이 길 수 있어 런타임 일꾼을 막지 않는 스레드에서 한다. 실패해도 복사본은 메모리에 그대로이고(`Store::unlock`) 다음 주기에 다시 한다.
    pub(crate) async fn retry_copy_migration(&self) -> bool {
        if self.store.persistent() {
            return true;
        }
        let vault = self.store.vault();
        if !vault.persistent() || vault.writes_held() {
            return false;
        }
        let store = self.store.clone();
        // 실패하면 `Store::unlock`이 이유를 적어 둔다(`Controller::data_not_saved`가 알린다)
        matches!(tokio::task::spawn_blocking(move || store.unlock()).await, Ok(Ok(_)))
    }

    /// 키를 늦게 받은 뒤의 저장. 앱이 끝나는 중이면 마지막 저장 창구가 닫혀 있어(`finish_session`이 키 없이 지나갔다) 평소 저장이 거절되므로
    /// 닫힌 뒤에도 쓰는 길로 마지막 세션을 쓴다. 아니면 평소 저장이다.
    /// 합치기를 끝내면서(`SessionSink::end_merge`) 저장 허용을 되돌리고 한 번 저장한다. 되돌리는 것과 저장이 한 잠금 안에서 일어나, 그 사이에 시작한 끝내기는
    /// 합치는 중으로 보고 모습을 쥐거나(여기서 쓴다), 이미 끝난 합치기 뒤라 평소처럼 쓴다. `was_ready`는 합치기 전에 저장이 허용돼 있었는가.
    /// 세션 파일에 지금 탭이 적혔는가를 돌려준다(`SessionSink::end_merge`). 복원이 아직 돌지 않아 쓰지 못한 경우도 false다.
    fn save_after_unlock(&self, was_ready: bool, unopened: Option<&SavedSession>) -> bool {
        let wrote = self.session.end_merge(self.store.vault(), &self.session_path(), &self.session_ready, was_ready, |closed, held| {
            if !self.settings().restore_session || !self.session_ready.load(Ordering::SeqCst) {
                return None;
            }
            if !closed {
                return self.snapshot_json();
            }
            // Before opening starts, match the original against the quit snapshot exactly
            // once. During opening, restore_windows already added only outstanding slots.
            match unopened {
                Some(old) => with_unopened(held?, old),
                None => held.map(str::to_owned),
            }
        });
        wrote && (!self.settings().restore_session || self.session_ready.load(Ordering::SeqCst))
    }

    fn startup_tabs(&self) -> (Vec<Tab>, Vec<String>) {
        let st = self.st.lock().unwrap();
        let tabs = persisted_tabs(&st);
        let keys = tabs.iter().map(|t| {
            if st.frozen.contains_key(&t.id) || crate::doc::is_post_now(&st, &t.id) {
                if let Some(mut saved) = self.saved_tab(&st, t) {
                    if saved.post && saved.copy.is_none() {
                        if let Some(f) = st.frozen.get(&t.id) {
                            saved.copy = self.session.backup.lock().unwrap().placeholders.get(&f.copy).cloned();
                        }
                    }
                    return restore_key(&saved);
                }
            }
            t.url.clone()
        }).collect();
        (tabs, keys)
    }

    /// 저장된 탭 중 지금 열려 있지 않은 것을 모두 세션에 이어 적는 탭으로 올린다(탭을 열지 않는다).
    fn carry_unopened(&self, saved: &SavedSession) {
        let (_, open) = self.startup_tabs();
        let all: Vec<&SavedWindow> = saved.windows.iter().collect();
        let already = match_open(&all, &open);
        let left = all.iter().enumerate().flat_map(|(wi, w)| w.tabs.iter().enumerate().map(move |(ti, t)| (wi, ti, t))).filter(|(wi, ti, _)| !already.contains(&(*wi, *ti)));
        self.carried.lock().unwrap().extend(left.map(|(_, _, t)| Carried::new(None, t)));
    }

    pub(crate) fn prev_session_path(&self) -> PathBuf {
        self.settings().data_dir.join(PREV_FILE)
    }

    pub(crate) fn load_previous(&self) -> Option<SavedSession> {
        if self.session.discard_previous.load(Ordering::SeqCst) { return None; }
        load(self.store.vault(), &self.prev_session_path())
    }

    /// 되살리지 않고 남겨 둔 지난 세션이 쓰는 복사본 id들.
    pub(crate) fn prev_copies(&self) -> HashSet<String> {
        let mut copies = self.session.backup.lock().unwrap().pending.as_ref().map(|(s, _)| s.copies()).unwrap_or_default();
        if let Some(prev) = self.load_previous() {
            copies.extend(prev.copies());
        }
        copies
    }

    /// 지난 세션을 `session-prev.json`에 남긴다(다음에 쓸 세션이 `session.json`을 덮어쓰기 전에). 남겨 두는 것은 가장 최근의 지난 세션 하나뿐이다:
    /// 탭이 하나도 없는 세션은 남기지 않고(앞서 남긴 세션을 빈 세션으로 바꾸지 않는다), 새로 쓰는 데 실패하면(키가 없다) 앞서 남긴 세션이 그대로 있다.
    fn keep_previous(self: &Arc<Self>, saved: &SavedSession) {
        if !saved.windows.iter().any(|w| !w.tabs.is_empty()) {
            return;
        }
        let _last = self.session.last.lock().unwrap();
        self.session.backup.lock().unwrap().pending = Some((saved.clone(), Arc::downgrade(self)));
        match self.session.flush_backup(self.store.vault(), &self.session_path()) {
            Ok(true) => crate::trace::log(format!("session kept aside: {} windows", saved.windows.len())),
            Ok(false) => {}
            Err(e) => crate::trace::log(format!("cannot keep the previous session aside: {e}")),
        }
    }

    /// 남겨 둔 지난 세션을 지금 되살린다(`Controller::restore_previous_session`). 되살린 탭 수.
    pub(crate) async fn restore_previous_session(self: &Arc<Self>) -> usize {
        let _turn = self.session.restore_turn.lock().await;
        let (prev, generation) = {
            let backup = self.session.backup.lock().unwrap();
            let Some(prev) = self.load_previous() else { return 0 };
            (prev, backup.generation)
        };
        // 되살리는 동안 복사본이 지워지지 않게 이 세션의 복사본을 지킨다(저장된 세션 파일에 다시 적히면 그 뒤로는 세션이 지킨다)
        self.pending.lock().unwrap().extend(prev.copies());
        self.restore_windows(&prev, Some(generation), false).await.unwrap_or_default().0
    }

    // Publish failed slots before attempting I/O: the next ordinary save may become
    // the next startup's backup. A retry replaces only this generation's slots.
    fn commit_previous(&self, generation: u64, created: &[String], mut left: Vec<Carried>) {
        if self.session.is_closed() || !self.settings().restore_session {
            return;
        }
        let mut last = self.session.last.lock().unwrap();
        if self.session.is_closed() || !self.session_ready.load(Ordering::SeqCst) {
            return;
        }
        let mut accounted = HashSet::new();
        let (snapshot, interrupted) = {
            let st = self.st.lock().unwrap();
            // A late landing between unrestored() and this snapshot already owns its slot.
            left.retain(|c| c.tid.as_ref().is_none_or(|id| {
                seen_as(self.base(), st.tabs.get(id).map(|t| t.url.as_str()), st.frozen.contains_key(id)) == Seen::Stuck
            }));
            for c in &mut left {
                c.previous = Some(generation);
                accounted.extend(c.tid.iter().cloned());
            }
            {
                let mut carried = self.carried.lock().unwrap();
                carried.retain(|c| c.previous != Some(generation));
                carried.extend(left);
            }
            let interrupted: Vec<_> = st.interrupted_history.keys().cloned().collect();
            (self.snapshot_locked(&st, Some(&mut accounted)), interrupted)
        };
        // A target id alone is not a landing. Explicitly closed/renamed targets
        // are already accounted for, unlike a still blank or undiscovered target.
        if created.iter().any(|id| !accounted.contains(id)) {
            return;
        }
        let Ok(json) = serde_json::to_string(&snapshot) else { return };
        if !matches!(self.session.write_file(self.store.vault(), &self.session_path(), &json), Ok(true)) {
            return;
        }
        *last = json;
        let mut backup = self.session.backup.lock().unwrap();
        // A predecessor protects a saved slot but hasn't opened the requested page.
        if interrupted.iter().any(|id| backup.requested.contains_key(id)) { return }
        if backup.generation == generation && std::fs::remove_file(self.prev_session_path()).is_ok() {
            backup.placeholders.clear();
            backup.requested.clear();
            self.prev_fresh.store(false, Ordering::SeqCst);
        }
    }

    /// 저장된 세션을 연다. 중간에 실패하면 남은 탭을 세션에 이어 적는다.
    pub(crate) async fn restore_saved(self: &Arc<Self>, saved: &SavedSession) {
        match self.restore_windows(saved, None, false).await {
            Ok((n, _)) => crate::trace::log(format!("session restore: {n} tabs opened")),
            Err(e) => {
                // 복원이 중간에 실패했다: 저장된 탭을 모두 세션에 이어 적는다(비어 가는 탭 목록으로 세션 파일을 덮어쓰지 않는다)
                crate::trace::log(format!("session restore failed: {e}"));
                let (_, open) = self.startup_tabs();
                let all: Vec<&SavedWindow> = saved.windows.iter().collect();
                let already = match_open(&all, &open);
                let left = all.iter().enumerate().flat_map(|(wi, w)| w.tabs.iter().enumerate().map(move |(ti, t)| (wi, ti, t))).filter(|(wi, ti, _)| !already.contains(&(*wi, *ti)));
                *self.carried.lock().unwrap() = left.map(|(_, _, t)| Carried::new(None, t)).collect();
            }
        }
    }

    /// 시작 설정이 "특정 페이지"일 때 그 주소들을 연다. 주소를 줘서 시작했거나(다른 앱이 보낸 링크) 시작 중에 사용자가 탭을 연 경우는 건드리지 않는다.
    async fn open_startup_urls(self: &Arc<Self>, urls: &[String]) {
        let urls: Vec<&String> = urls.iter().filter(|u| !u.trim().is_empty()).collect();
        if urls.is_empty() {
            return;
        }
        let end = Instant::now() + Duration::from_secs(10);
        while self.st.lock().unwrap().tabs.list().is_empty() && Instant::now() < end {
            sleep(100).await;
        }
        sleep(700).await;
        let existing = persisted_tabs(&self.st.lock().unwrap());
        if existing.len() > 1 || existing.iter().any(|t| !is_pristine(&t.url)) {
            return;
        }
        let mut opened = 0;
        for (i, u) in urls.iter().enumerate() {
            crate::app_nav::expect(u);
            let r = self.create_session_target(json!({ "url": u, "background": i > 0 })).await;
            if r.is_ok() {
                opened += 1;
            } else {
                crate::app_nav::forget(u);
            }
        }
        // 시작 때 떠 있던 빈 탭은 열린 페이지가 대신한다
        if opened > 0 {
            for t in &existing {
                self.close_pristine_start(t).await;
            }
        }
        crate::trace::log(format!("startup pages: {opened} of {} opened", urls.len()));
    }

    // Creating the replacements can take seconds. Recheck Chromium's history
    // and the current tab state, and never force-close a possibly reused tab.
    async fn close_pristine_start(&self, original: &Tab) {
        if recorded_on_close(original) || !is_pristine(&original.url) {
            return;
        }
        let Ok(session) = self.session_of(&original.id) else { return };
        let history = self.cdp.page(&session, "Page.getNavigationHistory", json!({}));
        let Ok(Ok(h)) = tokio::time::timeout(Duration::from_secs(1), history).await else { return };
        if !h["entries"].as_array().is_some_and(|v| v.len() == 1 && v[0]["url"].as_str().is_some_and(is_pristine)) {
            return;
        }
        {
            let st = self.st.lock().unwrap();
            let Some(t) = st.tabs.get(&original.id) else { return };
            if !persists(&st, t) || recorded_on_close(t) || t.loading || t.keep || !is_pristine(&t.url)
                || st.session_of_tab.get(&t.id) != Some(&session) {
                return;
            }
        }
        let _ = self.cdp.page(&session, "Page.close", json!({})).await;
    }

    /// 탭에 세션이 붙기를 기다렸다가 주소로 이동한다.
    async fn navigate_when_attached(&self, tid: &str, url: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !self.st.lock().unwrap().tabs.get(tid).is_some_and(|t| t.attached) {
            sleep(50).await;
        }
        if let Ok(session) = self.session_of(tid) {
            crate::app_nav::expect(url);
            let _ = self.cdp.page(&session, "Page.navigate", json!({ "url": url })).await;
        }
    }

    pub(crate) async fn open_synced_window(self: &Arc<Self>, window: SavedWindow) -> Result<usize> {
        let _turn = self.session.restore_turn.lock().await;
        let requested = window.tabs.len();
        let (opened, _) = self.restore_windows(&SavedSession { windows: vec![window] }, None, true).await?;
        self.save_session();
        if opened != requested {
            return Err(crate::error::other("not all synced tabs opened"));
        }
        Ok(opened)
    }

    /// Synced windows are explicitly opened in full, including duplicate URLs.
    async fn restore_windows(self: &Arc<Self>, saved: &SavedSession, previous: Option<u64>, synced: bool) -> Result<(usize, usize)> {
        let manual = previous.is_some() || synced;
        let windows: Vec<&SavedWindow> = saved.windows.iter().filter(|w| !w.tabs.is_empty()).collect();
        if windows.is_empty() {
            return Ok((0, 0));
        }
        // 시작 창의 첫 탭이 뜰 때까지 기다린다(컨트롤러는 창보다 먼저 시작한다). 크롬이 스스로 복원했다면 그 탭들이 잠시 뒤 모두 보인다.
        let end = Instant::now() + Duration::from_secs(10);
        while self.st.lock().unwrap().tabs.list().is_empty() && Instant::now() < end {
            sleep(100).await;
        }
        sleep(700).await;
        let base = self.base().to_string();
        // 시크릿 탭과 에이전트 작업공간의 탭은 세션에 적히지 않으므로 맞춰 보지도, 시작 탭으로 닫지도 않는다
        let merging = !manual && self.session.merging.load(Ordering::SeqCst);
        let (existing, mut keys) = {
            let _last = merging.then(|| self.session.last.lock().unwrap());
            if merging {
                if self.session.is_closed() {
                    // Quit during the initial wait: there are no restore targets yet.
                    self.carry_unopened(saved);
                    let mut held = self.session.held.lock().unwrap();
                    *held = held.as_deref().and_then(|h| with_unopened(h, saved));
                    return Ok((0, 0));
                }
                *self.session.quit_targets.lock().unwrap() = Some(HashSet::new());
            }
            self.startup_tabs()
        };
        if let Some(generation) = previous {
            let requested = {
                let backup = self.session.backup.lock().unwrap();
                (backup.generation == generation).then(|| backup.requested.clone()).unwrap_or_default()
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            for (tab, key) in existing.iter().zip(&mut keys) {
                let Some(orig) = requested.get(&tab.id) else { continue };
                if key == orig || *key != tab.url || !is_http(key) || frozen_url::is_frozen(&base, key) { continue }
                let Ok(session) = self.session_of(&tab.id) else { continue };
                let history = self.cdp.page(&session, "Page.getNavigationHistory", json!({}));
                let Ok(Ok(h)) = tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), history).await else { continue };
                let current = h["currentIndex"].as_u64().and_then(|i| h["entries"].get(i as usize));
                if current.is_some_and(|e| e["url"] == tab.url && e["userTypedURL"].as_str() == Some(orig.as_str())) {
                    *key = orig.clone();
                }
            }
            // Resume only after checking redirects: navigation must not spend another
            // tab's verification budget. Keep the already built prefix, including Back.
            for tab in &existing {
                let Some(orig) = requested.get(&tab.id) else { continue };
                let (start, saved) = {
                    let st = self.st.lock().unwrap();
                    let Some((page, start, saved)) = st.interrupted_history.get(&tab.id) else { continue };
                    if saved.post || saved.url != *orig || !is_http(orig)
                        || !st.frozen.get(&tab.id).is_some_and(|f| f.lazy && &f.copy == page)
                        || !st.tabs.get(&tab.id).is_some_and(|t| t.attached && t.url == tab.url && persists(&st, t))
                        || !frozen_url::parse(&base, &tab.url).is_some_and(|p| &p.id == page) { continue }
                    (*start, saved.clone())
                };
                let (mut seq, cur) = restore_sequence(&base, &saved, orig);
                seq[start] = tab.url.clone();
                let scroll = live_target(&saved, saved.copy.as_deref().and_then(|id| self.store.meta(id)).as_ref());
                self.build_history(&tab.id, &seq[start..], cur - start, scroll, Some(&saved)).await;
            }
        }
        let mut started_from: Vec<usize> = keys.iter().enumerate().filter(|(_, key)| !is_pristine(key)).map(|(i, _)| i).collect();
        // 같은 주소가 여럿 열려 있어도 저장된 탭과 짝이 엇갈리지 않게 열린 탭을 창 차례, 창 안의 탭 줄 자리 차례로 놓는다(세션을 저장할 때의 순서와 같다: `snapshot`)
        let mut window_order: Vec<i64> = Vec::new();
        for t in &existing {
            if !window_order.contains(&t.window_id) {
                window_order.push(t.window_id);
            }
        }
        let window_rank = |i: usize| window_order.iter().position(|w| *w == existing[i].window_id).unwrap_or(usize::MAX);
        started_from.sort_by_key(|i| (window_rank(*i), existing[*i].strip.unwrap_or(i64::MAX), *i));
        let started: Vec<String> = started_from.iter().map(|i| keys[*i].clone()).collect();
        let started_window: Vec<usize> = started_from.iter().map(|i| window_rank(*i)).collect();
        // 탭마다 맞춰 본다: 이미 열려 있는 주소(크롬이 직접 복원했거나, 주소를 줘서 시작했다)는 겹쳐 열지 않고, 나머지 저장된 탭은 모두 되살린다.
        // 열린 탭이 하나라도 저장된 주소와 같다고 복원 전체를 건너뛰면 나머지 탭이 세션에서 지워진다.
        // 사용자가 요청한 되살림(`manual`)도 같다: 이미 열려 있는 주소를 겹쳐 열면 같은 탭이 둘이 된다
        let open_pairs = if synced { Vec::new() } else { match_restore_pairs(&windows, &started, &started_window) };
        let open_already: HashSet<(usize, usize)> = open_pairs.iter().map(|(saved, _)| *saved).collect();
        // 주소를 줘서 시작했거나 시작 중에 탭을 더 연 사용자(Cmd+T)의 탭은 앞에 남고, 저장된 탭은 뒤에 연다
        let keep_start = !synced && (manual || keeps_start_tabs(existing.len(), started.len()));
        let have_window = !existing.is_empty() && !manual;
        crate::trace::log(format!("session restore: {} tabs open at start, {} of the saved tabs already open", existing.len(), open_already.len()));
        // 창마다 탭을 다 넣은 뒤에 보인다(`WindowHold`): 새 창은 만들 때 잡고, 시작 창은 앱이 켜질 때 잡아 두었다
        let hold = self.window_hold.read().unwrap().clone();

        let mut created: Vec<String> = Vec::new();
        let mut attempts: Vec<Attempt> = Vec::new();
        let mut actives: Vec<Option<String>> = Vec::new();
        let mut first_window_tabs = 0;
        // 뒤로/앞으로 가기 기록을 쌓을 탭: (탭, 차례로 불러올 주소들, 현재 항목의 자리, 돌아온 현재 항목에서 맞출 스크롤과 안쪽 칸)
        let mut histories = Vec::new();
        // 창을 저장한 자리로 옮길 곳: (창에서 처음 만든 탭 또는 시작 창의 탭, 저장한 자리)
        let mut places: Vec<(String, crate::session::SavedBounds)> = Vec::new();
        // 만든 탭의 (창 차례, 탭 차례, 탭 id): 고정·그룹을 맞출 때 쓴다
        let mut made: Vec<(usize, usize, String)> = Vec::new();
        // 저장된 창마다 그 탭이 들어가야 할 창과, 만든 탭이 실제로 들어간 창(`stray_moves`): 새 창을 만들지 않는 탭은 크로미움이 가장 최근에 활성이던 창에
        // 열므로 복원 중에 다른 창이 활성이 되면 엉뚱한 창에 들어간다. 시작 창을 쓰는 첫 창은 시작 탭의 창, 새 창은 그 창을 만든 첫 탭의 창이 제 창이다
        let mut homes: Vec<Option<i64>> = vec![None; windows.len()];
        let mut landed: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        let start_home = match existing.first() {
            Some(t) if have_window => self.window_for_target(&t.id).await,
            _ => None,
        };
        for (wi, w) in windows.iter().enumerate() {
            let mut active_id: Option<String> = None;
            let mut first_in_window = true;
            // 이 창을 처음 표시할 때 잡아 둔 표(새 창을 만들 때 건다)
            let mut held: Option<u64> = None;
            for (ti, t) in w.tabs.iter().enumerate() {
                if open_already.contains(&(wi, ti)) {
                    continue;
                }
                let first_made = first_in_window;
                let new_window = first_in_window && (wi > 0 || !have_window);
                let foreground = new_window || (t.active && !keep_start);
                let meta = t.copy.as_deref().and_then(|c| self.store.meta(c));
                let on_disk = meta.is_some();
                // 복사본으로 여는 탭은 그 복사본이 그려진 확대 단계의 호스트로 연다(`frozen_url::zoom_base`): 동결 때와 같은 배율로 보인다
                let url = frozen_url::at_zoom(&base, &open_url(&base, t, on_disk), meta.as_ref().and_then(|m| m.zoom));
                // 뒤로/앞으로 가기 기록이 있으면 쌓는다(`build_history`). 복사본·자리표시 화면으로 여는 탭은 곧바로 그 화면으로 열고 기록은 그 문서 안에서 만든다:
                // 탭이 처음부터 마지막 제목·아이콘이다(항목마다 자리표시 화면을 불러오면 탭 줄의 제목·아이콘이 항목 수만큼 바뀌었다). 진짜 페이지로 여는 탭은 첫 항목으로 연다
                let (seq, cur) = restore_sequence(&base, t, &url);
                let seq_first = self.first_url(&seq, cur).to_string();
                // CDP로 동결 화면을 내주는 구현(시험)은 탭에 세션이 붙은 뒤에야 그 주소를 열 수 있다
                let late = self.server.attach_before_navigate() && frozen_url::is_frozen(&base, &seq_first);
                let first_url = if late { "about:blank" } else { seq_first.as_str() };
                let frozen_open = frozen_url::is_frozen(&base, &url);
                // 이 크로미움은 탭 만들기의 시작 출처를 `"null"`로 보내므로, 앱의 요청 검사가 알아보도록 먼저 적어 둔다(`app_nav`)
                crate::app_nav::expect(first_url);
                let mut params = json!({ "url": first_url, "background": !foreground, "newWindow": new_window });
                // 새 창은 저장한 자리에 바로 만든다(화면 밖이면 지금 화면 안으로 끌어들인 자리)
                let place = w.bounds.as_ref().filter(|_| new_window).and_then(|b| self.create_params(b).map(|(rect, _)| (rect, b)));
                if let Some((rect, _)) = &place {
                    params["left"] = json!(rect.left);
                    params["top"] = json!(rect.top);
                    params["width"] = json!(rect.width);
                    params["height"] = json!(rect.height);
                }
                // 새 창은 처음 표시될 때부터 이 창의 탭을 다 만들 때까지 보이지 않게 잡아 둔다(탭 줄이 한 칸씩 늘어나는 것이 보이지 않게)
                let token = hold.as_ref().filter(|_| new_window).map(|h| h.arm());
                let r = self.create_session_target(params).await;
                if let (Some(h), Some(token)) = (&hold, token) {
                    h.disarm(token);
                }
                let Some(tid) = r.ok().and_then(|v| v.get("targetId").and_then(Value::as_str).map(String::from)) else {
                    crate::app_nav::forget(first_url);
                    attempts.push(Attempt { tid: None, tab: t.clone(), frozen_open });
                    // 창을 만들지 못했다: 그 사이 잡힌 창이 있으면 바로 보인다(다음 탭이 새 창을 다시 만든다)
                    if let (Some(h), Some(token)) = (&hold, token) {
                        h.release(token);
                    }
                    continue;
                };
                if let (Some(h), Some(token)) = (&hold, token) {
                    // 잡은 창이 이 탭의 창인지 앱이 맞춰 본다(표는 "이 호출 동안 처음 표시되는 창"을 잡으므로 사용자가 같은 때 연 창을 잡을 수 있다)
                    h.created(token, &tid);
                    held = Some(token);
                }
                attempts.push(Attempt { tid: Some(tid.clone()), tab: t.clone(), frozen_open });
                if let Some(generation) = previous.filter(|_| !t.post && is_http(&t.url)) {
                    let mut backup = self.session.backup.lock().unwrap();
                    if backup.generation == generation { backup.requested.insert(tid.clone(), t.url.clone()); }
                }
                // 동결 화면으로 여는 탭(복사본·자리표시)도 저장한 스크롤 위치로 돌아가게 맡긴다: 복사본은 지난 실행에서 읽던 자리(동결 때의 자리와 다를 때),
                // 자리표시는 되살릴 때 맞출 자리. 예전에는 활성 탭만 맞춰 다른 살아 있던 탭은 되살리면 맨 위였고, 읽던 복사본은 동결 때의 자리로 열렸다.
                // 맨 위(0, 0)도 읽던 자리다: 반쯤에서 얼린 복사본을 맨 위로 올려 읽다 끝냈으면 맨 위로 연다(모르는 자리는 `None`이다)
                if let Some(page) = frozen_url::parse(&base, &url).map(|p| p.id) {
                    if let (Some(generation), Some(copy)) = (previous, t.copy.as_ref().filter(|_| t.post && !on_disk)) {
                        let mut backup = self.session.backup.lock().unwrap();
                        if backup.generation == generation {
                            backup.placeholders.insert(page.clone(), copy.clone());
                        }
                    }
                    if on_disk && !t.pane_scroll.is_empty() {
                        self.session.pane_readings.lock().unwrap().insert((tid.clone(), page.clone()), t.pane_scroll.clone());
                    }
                    if let Some(at) = frozen_reading(t, meta.as_ref()) {
                        self.leave_reading_at(&tid, &page, at);
                    }
                }
                // 진짜 페이지로 여는 탭(활성 탭, 재우지 않기 탭, http가 아닌 주소)은 저장된 자리로 돌려 놓는다. 활성인지가 아니라 진짜 페이지로 열리는지로 가른다:
                // 예전에는 활성 탭만 맞춰, 보이지 않는 재우지 않기 탭은 맨 위로 열렸다. 고른 복사본이 있으면 그 복사본이 적어 둔 안쪽 칸·동영상 위치도 맞춘다
                // (예전에는 바깥 위치만 넘겨, 바깥은 맨 위이고 안쪽 칸만 스크롤된 앱은 맨 위로 열렸다).
                // 탭을 만든 답을 받자마자 맡긴다: 창을 묻는 사이 탭이 붙고 첫 문서가 커밋되면 두 길(`finish_attach`·`on_main_navigated`) 모두 맡긴 것이 없어 지나간다.
                // 그래도 그 둘이 이 답보다 먼저 왔을 수 있어, 이미 붙은 탭이면 여기서 시작한다(`start_restore_if_attached`)
                let live = if frozen_open { None } else { live_target(t, meta.as_ref()) };
                // 현재 항목이 마지막이면 지금 맡긴다. 뒤에 항목이 더 있으면 쌓는 동안 그 항목을 지나치며 맞춰 봐야 소용없고 그 항목으로 되돌아오며 다시 불러오므로,
                // 되돌아오기 직전에 맡긴다(`build_history`)
                let at_end = cur + 1 == seq.len();
                if let Some((x, y, fid)) = live.clone().filter(|_| at_end) {
                    self.st.lock().unwrap().restore.insert(tid.clone(), Restore { x, y, fid, page: Some(url.clone()), ..Default::default() });
                    self.start_restore_if_attached(&tid);
                }
                if let Some((_, b)) = place {
                    places.push((tid.clone(), b.clone()));
                }
                let at = self.window_for_target(&tid).await;
                if first_made {
                    homes[wi] = if new_window { at } else { start_home.or(at) };
                }
                if let Some(at) = at {
                    landed.insert(tid.clone(), at);
                }
                first_in_window = false;
                if late {
                    let delay = self.restore_nav_delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        // 시험: 이동을 미뤄 그 탭이 복원 기다림(3초)을 넘겨 늦게 동결 화면이 되게 한다
                        let (me, tid, url) = (self.clone(), tid.clone(), seq_first.clone());
                        tokio::spawn(async move {
                            sleep(delay).await;
                            me.navigate_when_attached(&tid, &url).await;
                        });
                    } else {
                        self.navigate_when_attached(&tid, &seq_first).await;
                    }
                }
                if t.active {
                    active_id = Some(tid.clone());
                }
                if seq.len() > 1 {
                    // 탭을 만든 순간부터 쌓기가 끝날 때까지 자리표시 화면을 되살리지 않는다: 첫 항목이 보이는 탭에서 열렸다고 되살리면 그 항목이 진짜 주소로 바뀐다
                    self.st.lock().unwrap().history_rebuilding.insert(tid.clone());
                    histories.push((tid.clone(), seq, cur, live.filter(|_| !at_end), t));
                }
                if wi == 0 {
                    first_window_tabs += 1;
                }
                made.push((wi, ti, tid.clone()));
                created.push(tid);
            }
            actives.push(active_id);
            // 첫 창의 탭을 다 만들었다: 시작 창을 마무리한 뒤에 보인다. 아래 두 일은 예전에는 모든 창을 만든 뒤에 했는데, 시작 창은 그때까지 보이지 않게 잡혀 있으므로
            // 첫 창의 탭만 다 만들면 바로 한다(시작 탭이 탭 줄에서 사라지고 창이 저장한 자리로 옮겨 가는 것이 보이지 않게)
            if wi == 0 {
                // 이미 열려 있는 시작 창을 쓴 첫 창도 저장한 자리로 옮긴다. 시작 탭은 곧 닫히므로 그 창에 새로 만든 첫 탭(없으면 시작 탭)으로 창을 찾는다
                let mut start_place: Option<(String, SavedBounds)> = None;
                if !manual && have_window && !open_already.iter().any(|(wi, _)| *wi == 0) {
                    let in_window = made.iter().find(|(wi, _, _)| *wi == 0).map(|(_, _, id)| id.clone()).or_else(|| existing.first().map(|t| t.id.clone()));
                    if let (Some(b), Some(id)) = (w.bounds.clone(), in_window) {
                        start_place = Some((id.clone(), b.clone()));
                        places.push((id, b));
                    }
                }
                // 시작 때 떠 있던 빈 탭은 되살린 탭으로 대신한다
                if !synced && !keep_start && first_window_tabs > 0 {
                    for t in &existing {
                        self.close_pristine_start(t).await;
                    }
                }
                if have_window {
                    // 시작 창은 앱이 켜질 때부터 잡혀 있다: 저장한 자리로 옮긴 뒤에 보인다(기본 자리에 보였다가 옮겨 가지 않게. 아래에서 한 번 더 맞춘다)
                    if let Some((id, b)) = &start_place {
                        self.place_window(id, b).await;
                    }
                    if let Some(h) = &hold {
                        h.release_start();
                    }
                }
            }
            // 이 창의 탭을 다 만들었다: 잡아 둔 새 창을 보인다
            if let (Some(h), Some(token)) = (&hold, held) {
                h.release(token);
            }
        }
        if !keep_start {
            for tid in actives.iter().rev().flatten() {
                let _ = self.cdp.browser("Target.activateTarget", json!({ "targetId": tid })).await;
            }
        }
        // 창은 모두 만들었다: 아직 잡혀 있는 창이 있으면(시작 창을 쓰지 않은 복원, 그 사이 다른 길로 잡힌 창) 모두 보인다
        if let Some(h) = &hold {
            h.release_all();
        }
        // 만든 탭이 모두 탭 표에 올라온 뒤에야 저장을 시작한다(그 전에 저장하면 아직 안 보이는 탭이 세션에서 빠진다)
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !created.iter().all(|c| self.st.lock().unwrap().tabs.get(c).is_some()) {
            sleep(100).await;
        }
        // 다른 창에 열린 탭을 제 창으로 되돌린다(고정·그룹보다 먼저: 그룹은 한 창의 탭끼리만 된다). 탭을 만든 뒤 시간이 지났으므로(사용자가 탭을 끌어 옮겼을 수 있다)
        // 잘못 간 탭이 있는 창의 탭은 지금 든 창을 다시 읽고 옮긴다(`stray_moves`). 옮긴 탭의 창 번호는 바로 다시 읽는다
        let astray: HashSet<usize> = made.iter().filter(|(wi, _, id)| homes[*wi].is_some_and(|h| landed.get(id).is_some_and(|l| *l != h))).map(|(wi, _, _)| *wi).collect();
        let mut now: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for (_, _, id) in made.iter().filter(|(wi, _, _)| astray.contains(wi)) {
            if let Some(w) = self.window_for_target(id).await {
                now.insert(id.clone(), w);
            }
        }
        let moves = stray_moves(&made, &homes, &landed, &now);
        if !moves.is_empty() {
            let strays: usize = moves.iter().map(|m| m.targets.iter().filter(|id| !m.anchors.contains(id)).count()).sum();
            crate::trace::log(format!("session restore: {strays} tabs opened in another window; moving them back to their own window"));
            let failed = self.bridge_apply(&crate::bridge::Plan { moves: moves.clone(), ..Default::default() }).await;
            if failed > 0 {
                crate::trace::log(format!("session restore: {failed} windows did not get their tabs back"));
            }
            for id in moves.iter().flat_map(|m| m.targets.iter()) {
                self.update_window(id).await;
            }
            // 옮긴 탭은 제 창에 뒤 탭으로 들어가므로, 잘못 간 창에서 골라 두었던 활성 탭이 제 창에서는 골라지지 않은 채 남는다: 옮긴 활성 탭만 다시 고른다.
            // 옮기지 않은 창의 선택은 건드리지 않는다(복원 중에 사용자가 고른 탭을 덮지 않게). 다시 고르면 그 창이 앞으로 오므로, 첫 창이 그 뒤로
            // 밀렸으면 첫 창의 활성 탭을 마지막에 골라 맨 앞 창을 그대로 둔다
            if !keep_start && failed < moves.len() {
                let moved: HashSet<&String> = moves.iter().flat_map(|m| m.targets.iter()).collect();
                let again: Vec<&String> = actives.iter().rev().flatten().filter(|t| moved.contains(t)).collect();
                for tid in &again {
                    let _ = self.cdp.browser("Target.activateTarget", json!({ "targetId": tid })).await;
                }
                if let Some(first) = actives.first().and_then(|a| a.as_ref()).filter(|f| !again.is_empty() && again.last() != Some(f)) {
                    let _ = self.cdp.browser("Target.activateTarget", json!({ "targetId": first })).await;
                }
            }
        }
        // "이 탭 재우지 않기"를 켜 두었던 탭은 다시 켠다(저장된 탭은 새 탭으로 열리므로 id가 달라 이어 주어야 한다)
        // 이미 열려 있어 새로 만들지 않은 탭(크롬이 직접 복원했거나 주소를 줘서 시작한 탭)도 저장된 짝의 표시를 이어 받는다
        {
            let mut st = self.st.lock().unwrap();
            for (wi, ti, tid) in &made {
                if !windows[*wi].tabs[*ti].keep {
                    continue;
                }
                if let Some(t) = st.tabs.get_mut(tid) {
                    t.keep = true;
                    st.skip.insert(tid.clone(), crate::policy::Skip::KeepTab);
                }
            }
        }
        // 이미 열려 있는 탭은 이미 동결 화면일 수도 있어, 켜기만 하지 않고 진짜 주소로 되살린다(`carry_saved_keep`)
        let matched: Vec<(String, &SavedTab)> =
            open_pairs.iter().filter_map(|((wi, ti), at)| Some((existing.get(*started_from.get(*at)?)?.id.clone(), &windows[*wi].tabs[*ti]))).collect();
        futures_util::future::join_all(matched.iter().map(|(tid, saved)| self.carry_saved_keep(tid, saved))).await;
        // 뒤로/앞으로 가기 기록: 탭마다 자리표시 화면을 차례로 쌓아 올린다(탭끼리는 함께 한다)
        let builds = histories.iter().map(|(tid, urls, cur, scroll, saved)| self.build_history(tid, urls, *cur, scroll.clone(), Some(*saved)));
        let built: usize = futures_util::future::join_all(builds).await.into_iter().sum();
        if !histories.is_empty() {
            crate::trace::log(format!("session restore: back/forward history rebuilt for {} tabs ({built} entries)", histories.len()));
        }
        // 창 위치·상태(최대화·전체 화면)
        if !places.is_empty() {
            crate::trace::log(format!("session restore: placing {} windows", places.len()));
        }
        for (tid, b) in &places {
            self.place_window(tid, b).await;
        }
        // 고정 탭과 탭 그룹
        let plan = restore_plan(&windows, &made);
        let failed = self.bridge_apply(&plan).await;
        if failed > 0 {
            crate::trace::log(format!("session restore: {failed} pins or groups were not restored"));
            if synced {
                return Err(crate::error::other("not all synced pins or groups opened"));
            }
        }
        // 동결 화면으로 연 탭이 실제로 그 화면이 됐는지 본다(요청이 막히거나 이동이 실패하면 빈 탭으로 남는다). 되지 못한 탭은 세션에 남긴다
        // 기다리는 동안 사용자가 되살리거나 이동하거나 닫은 탭은 그 탭 자체가 세션의 주인이므로 남기지 않는다(`Seen`)
        let end = Instant::now() + Duration::from_secs(3);
        let waiting = || attempts.iter().any(|a| a.frozen_open && a.tid.as_deref().is_some_and(|tid| self.seen_tab(tid) == Seen::Stuck));
        while Instant::now() < end && waiting() {
            sleep(100).await;
        }
        // 고정·그룹과 동결 화면이 자리를 잡은 뒤 한 번 더 맞춰 본다(창이 이미 그 자리에 있으면 아무것도 바뀌지 않는다)
        for (tid, b) in &places {
            self.place_window(tid, b).await;
        }
        if manual && !synced && created.is_empty() && open_already.is_empty() {
            // No progress: the intact previous-session file still owns every tab. Appending
            // them here would multiply them on every retry, including after a later success.
            return Ok((0, 0));
        }
        let left = unrestored(&attempts, |tid| self.seen_tab(tid));
        if !left.is_empty() {
            crate::trace::log(format!("session restore: {} tabs not restored, kept in the saved session", left.len()));
        }
        let tids: Vec<String> = left.iter().filter_map(|c| c.tid.clone()).collect();
        if synced {
            if !left.is_empty() {
                return Err(crate::error::other("not all synced tabs landed"));
            }
        } else if let Some(generation) = previous {
            self.commit_previous(generation, &created, left);
        } else {
            // Publish carried tabs and retire quit tracking in one turn with finish_session.
            let _last = merging.then(|| self.session.last.lock().unwrap());
            if merging {
                let ids = self.session.quit_targets.lock().unwrap().take();
                if let Some(ids) = ids.filter(|_| self.session.is_closed()) {
                    let mut held = self.session.held.lock().unwrap();
                    if let Some(snapshot) = held.as_deref().and_then(|h| serde_json::from_str::<SavedSession>(h).ok()) {
                        // One saved slot per target, including delayed replies. Never offset
                        // an outstanding duplicate against a sibling already in the snapshot.
                        let mut done = open_already.clone();
                        done.extend(made.iter().filter(|(_, _, id)| ids.contains(id)).map(|(wi, ti, _)| (*wi, *ti)));
                        let mut outstanding = Vec::new();
                        for (wi, w) in windows.iter().enumerate() {
                            for (ti, tab) in w.tabs.iter().enumerate() {
                                if !done.contains(&(wi, ti)) {
                                    outstanding.push(Carried::new(None, tab));
                                }
                            }
                        }
                        *held = serde_json::to_string(&with_carried(snapshot, &outstanding)).ok();
                    }
                }
            }
            *self.carried.lock().unwrap() = left;
        }
        // 위에서 본 뒤 항목을 올리기 전에 바뀐 탭이 있으면 바로 정리한다(그 사이의 탭 이벤트는 아직 항목이 없어 놓쳤다)
        for tid in &tids {
            self.settle_carried(tid);
        }
        Ok((created.len(), open_already.len()))
    }

    /// 복원이 연 탭의 지금 모습.
    fn seen_tab(&self, tid: &str) -> Seen {
        let st = self.st.lock().unwrap();
        seen_as(self.base(), st.tabs.get(tid).map(|t| t.url.as_str()), st.frozen.contains_key(tid))
    }

    /// 탭 `tid`의 상태가 바뀌었다(주소 변화, 동결 화면이 됨, 닫힘): 그 탭이 이어 적는 항목이었고 이제 그 탭이 세션의 주인이 됐거나 닫혔으면 항목을 뺀다.
    /// 뺀 항목의 복사본은 더는 세션이 지켜 주지 않으므로 쓰는 탭이 없을 때만 지운다(동결 화면이 된 탭은 그 복사본을 계속 쓴다). 뺀 항목이 있으면 true.
    pub(crate) fn settle_carried(&self, tid: &str) -> bool {
        if !self.carried.lock().unwrap().iter().any(|c| c.tid.as_deref() == Some(tid)) {
            return false;
        }
        let seen = self.seen_tab(tid);
        let (removed, still) = {
            let mut list = self.carried.lock().unwrap();
            let removed = settle(&mut list, tid, seen);
            (removed, carried_copies(&list))
        };
        if removed.is_empty() {
            return false;
        }
        let copies = carried_copies(&removed);
        {
            let mut pending = self.pending.lock().unwrap();
            for c in copies.iter().filter(|c| !still.contains(*c)) {
                pending.remove(c);
            }
        }
        for c in copies.iter().filter(|c| !still.contains(*c)) {
            self.release_copy(c);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "tabripple://frozen/";

    fn tab(url: &str, active: bool, copy: Option<&str>) -> SavedTab {
        SavedTab { url: url.into(), title: "제목".into(), copy: copy.map(String::from), active, pinned: false, scroll: None, post: false, ..Default::default() }
    }

    /// POST 결과였던 탭은 활성이었어도 진짜 주소로 열지 않고, 열어 봐도 되살리지 않는 자리표시 화면으로 연다. 옛 세션 파일(post 칸 없음)도 읽힌다.
    #[test]
    fn post_result_tabs_open_as_held_placeholders() {
        let mut t = tab("https://shop.com/pay", true, None);
        t.post = true;
        let p = frozen_url::parse(B, &open_url(B, &t, false)).unwrap();
        assert!(p.lazy && p.post && p.orig.as_deref() == Some("https://shop.com/pay"));
        let old: SavedTab = serde_json::from_str(r#"{"url":"https://a.com/","title":"t","copy":null,"active":true,"pinned":false,"scroll":null}"#).unwrap();
        assert!(!old.post);
    }

    fn attempt(tid: Option<&str>, url: &str, copy: Option<&str>, frozen_open: bool) -> Attempt {
        Attempt { tid: tid.map(String::from), tab: tab(url, false, copy), frozen_open }
    }

    /// 복원이 막혀 되살아나지 못한 탭(탭을 못 만들었거나, 동결 화면이 되지 못한 탭)은 세션에 남고 복사본도 지켜진다. 잘 뜬 탭과 진짜 페이지로 연 탭은 해당하지 않는다.
    #[test]
    fn tabs_that_failed_to_restore_stay_in_the_session_with_their_copies() {
        let attempts = [
            attempt(Some("t1"), "https://a.com/", Some("ca"), true),  // 동결 화면이 됨
            attempt(Some("t2"), "https://b.com/", Some("cb"), true),  // 동결 화면이 되지 못함(요청이 막힘)
            attempt(None, "https://c.com/", Some("cc"), true),        // 탭을 만들지 못함
            attempt(Some("t4"), "https://d.com/", Some("cd"), false), // 활성 탭: 진짜 페이지로 열었고 복사본은 더는 쓰지 않는다
        ];
        let seen = |tid: &str| if tid == "t1" { Seen::Landed } else { Seen::Stuck };
        let left = unrestored(&attempts, seen);
        assert_eq!(left.iter().map(|c| c.tab.url.as_str()).collect::<Vec<_>>(), ["https://b.com/", "https://c.com/"]);
        assert_eq!(left.iter().map(|c| c.tid.as_deref()).collect::<Vec<_>>(), [Some("t2"), None], "탭을 만든 항목은 그 탭의 id를 들고 있다");
        assert_eq!(carried_copies(&left), HashSet::from(["cb".to_string(), "cc".to_string()]));
        // 모두 잘 떴으면 남길 것이 없다
        assert!(unrestored(&attempts[..1], |_| Seen::Landed).is_empty());

        // 지금 열린 탭만 담긴 세션(복원 직후의 스냅샷)에 덧붙이면 복사본이 세션이 쓰는 복사본에 남는다: 세션 파일이 가리키는 복사본은 고아가 아니다
        let open_now = SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://a.com/", true, Some("ca"))], ..Default::default() }] };
        let saved = with_carried(open_now, &left);
        assert_eq!(saved.windows.len(), 1);
        assert_eq!(saved.windows[0].tabs.len(), 3);
        assert_eq!(saved.copies(), HashSet::from(["ca".to_string(), "cb".to_string(), "cc".to_string()]));
        // 남긴 탭이 활성 표시를 가져가지 않는다
        assert_eq!(saved.windows[0].tabs.iter().filter(|t| t.active).count(), 1);
        // 열린 창이 하나도 없어도 창을 만들어 담는다
        assert_eq!(with_carried(SavedSession::default(), &left).windows[0].tabs.len(), 2);
        assert_eq!(with_carried(SavedSession::default(), &[]), SavedSession::default());
    }

    /// 복원 중에 사용자가 되살리거나(진짜 페이지로 바뀜) 닫은 탭은 3초 뒤에 "복원하지 못한 탭"으로 다시 적지 않는다: 되살린 탭은 한 번만, 닫은 탭은 다음 실행에 없다.
    #[test]
    fn tabs_the_user_revived_or_closed_during_restore_are_not_carried() {
        let attempts = [
            attempt(Some("revived"), "https://a.com/", Some("ca"), true),
            attempt(Some("closed"), "https://b.com/", Some("cb"), true),
            attempt(Some("moved"), "https://c.com/", Some("cc"), true),
            attempt(Some("blank"), "https://d.com/", Some("cd"), true),
            attempt(Some("pending"), "https://e.com/", Some("ce"), true),
            attempt(None, "https://f.com/", Some("cf"), true),
        ];
        let seen = |tid: &str| match tid {
            "revived" => Seen::Moved,
            "closed" => Seen::Gone,
            "moved" => Seen::Moved,
            _ => Seen::Stuck,
        };
        let left = unrestored(&attempts, seen);
        assert_eq!(left.iter().map(|c| c.tab.url.as_str()).collect::<Vec<_>>(), ["https://d.com/", "https://e.com/", "https://f.com/"]);
        // 되살린 탭은 지금 열린 탭으로 한 번만 적힌다(이어 적는 항목에는 없다)
        let open_now = SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://a.com/", true, None), tab("https://c.com/", false, None)], ..Default::default() }] };
        let saved = with_carried(open_now, &left);
        let urls: Vec<&str> = saved.windows[0].tabs.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(urls.iter().filter(|u| **u == "https://a.com/").count(), 1);
        assert_eq!(urls.iter().filter(|u| **u == "https://c.com/").count(), 1);
        assert!(!urls.contains(&"https://b.com/"), "닫은 탭은 적지 않는다");
    }

    #[test]
    fn what_a_restored_tab_looks_like() {
        let u = |s: &'static str| Some(s);
        assert_eq!(seen_as(B, None, false), Seen::Gone);
        assert_eq!(seen_as(B, None, true), Seen::Gone, "닫힌 탭의 동결 표시가 남아 있어도 닫힌 것이다");
        assert_eq!(seen_as(B, u("tabripple://frozen/abc/t0"), true), Seen::Landed);
        assert_eq!(seen_as(B, u("https://a.com/"), false), Seen::Moved);
        assert_eq!(seen_as(B, u("chrome://settings/"), false), Seen::Moved);
        // 빈 탭, 오류 화면, 아직 동결 주소만 가리키는 탭은 화면이 되지 못한 채 남은 것이다
        let pointing = frozen_url::build(B, "0123456789abcdef0123456789abcdef", "https://a.com/");
        for stuck in ["", "about:blank", "chrome://newtab/", "chrome-error://chromewebdata/", pointing.as_str()] {
            assert_eq!(seen_as(B, Some(stuck), false), Seen::Stuck, "{stuck}");
        }
    }

    fn carried(tid: Option<&str>, url: &str, copy: &str) -> Carried {
        Carried { previous: None, tid: tid.map(String::from), tab: tab(url, false, Some(copy)) }
    }

    /// 이어 적던 탭이 늦게 동결 화면이 되거나, 이동하거나, 닫히면 항목이 빠진다. 아직 화면이 못 된 채면 남고, 탭을 못 만든 항목은 탭 이벤트로는 빠지지 않는다.
    #[test]
    fn a_carried_entry_is_dropped_when_its_tab_lands_moves_or_closes() {
        for (seen, dropped) in [(Seen::Landed, true), (Seen::Moved, true), (Seen::Gone, true), (Seen::Stuck, false)] {
            let mut list = vec![carried(Some("t1"), "https://a.com/", "ca"), carried(Some("t2"), "https://b.com/", "cb"), carried(None, "https://c.com/", "cc")];
            let removed = settle(&mut list, "t1", seen);
            assert_eq!(removed.len(), usize::from(dropped), "{seen:?}");
            assert_eq!(list.len(), 3 - usize::from(dropped), "{seen:?}");
            // 다른 탭과 탭을 못 만든 항목은 그대로
            assert!(list.iter().any(|c| c.tid.as_deref() == Some("t2")) && list.iter().any(|c| c.tid.is_none()));
            assert_eq!(carried_copies(&list).contains("ca"), !dropped);
            // 모르는 탭의 이벤트는 아무것도 지우지 않는다
            assert!(settle(&mut list, "nope", seen).is_empty());
        }
        // 늦게 동결 화면이 된 탭은 지금 열린 탭으로 적히고 이어 적는 목록에서는 빠져, 세션에 한 번만 있다
        let mut list = vec![carried(Some("t1"), "https://a.com/", "ca")];
        let before = with_carried(SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://z.com/", true, None)], ..Default::default() }] }, &list);
        assert_eq!(before.windows[0].tabs.len(), 2);
        settle(&mut list, "t1", Seen::Landed);
        let after = with_carried(SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://z.com/", true, None), tab("https://a.com/", false, Some("ca"))], ..Default::default() }] }, &list);
        assert_eq!(after.windows[0].tabs.iter().filter(|t| t.url == "https://a.com/").count(), 1);
    }

    /// 시작 때 저장된 탭 하나와 같은 주소가 열려 있어도(다른 앱이 보낸 주소) 나머지 저장된 탭은 모두 되살린다: 복원이 통째로 건너뛰어지면 나머지가 세션에서 지워졌다.
    #[test]
    fn an_open_tab_matching_one_saved_tab_does_not_skip_the_others() {
        let w = saved_abc();
        let windows = [&w];
        let m = match_open(&windows, &["https://a.com/".to_string()]);
        assert_eq!(m, HashSet::from([(0, 0)]));
        // 주소가 겹치는 저장된 탭이 둘이면 열린 탭 하나는 하나와만 짝이 된다
        let dup = SavedWindow { tabs: vec![tab("https://a.com/", false, None), tab("https://a.com/", false, None)], ..Default::default() };
        assert_eq!(match_open(&[&dup], &["https://a.com/".to_string()]).len(), 1);
        assert_eq!(match_open(&[&dup], &["https://a.com/".to_string(), "https://a.com/".to_string()]).len(), 2);
        // 아무것도 열려 있지 않거나 모두 다른 주소면 짝이 없다
        assert!(match_open(&windows, &[]).is_empty());
        assert!(match_open(&windows, &["https://z.com/".to_string()]).is_empty());
    }

    #[test]
    fn duplicate_pairs_reserve_local_matches_before_assigning_leftovers_in_order() {
        let window = |urls: &[&str]| SavedWindow { tabs: urls.iter().map(|u| tab(u, false, None)).collect(), ..Default::default() };
        let (a, b) = ("https://a.example/", "https://b.example/");
        let first = window(&[a, b, a, a]);
        let second = window(&[a, a, b]);
        let windows = [&first, &second];
        let open = [b, b, a, a, a, a, a].map(String::from);
        // Window 1 gets its first two A's before window 0 can claim any of them.
        // The unranked last A is still eligible in the fallback pass.
        assert_eq!(
            match_open_pairs(&windows, &open, &[0, 0, 1, 1, 1, 2]),
            [((0, 0), 4), ((0, 1), 0), ((0, 2), 5), ((0, 3), 6), ((1, 0), 2), ((1, 1), 3), ((1, 2), 1)]
        );
        assert_eq!(
            match_open_pairs(&windows, &open[..6], &[]),
            [((0, 0), 2), ((0, 1), 0), ((0, 2), 3), ((0, 3), 4), ((1, 0), 5), ((1, 2), 1)]
        );
    }

    /// 시작 중에 사용자가 연 빈 탭(Cmd+T)은 복원을 취소하지 않고, 앞에 남는다. 빈 탭 하나뿐이면 되살린 탭이 대신한다.
    #[test]
    fn extra_start_tabs_keep_their_place_and_never_cancel_the_restore() {
        assert!(!keeps_start_tabs(1, 0), "a single blank start tab is replaced by the restored tabs");
        assert!(!keeps_start_tabs(0, 0));
        assert!(keeps_start_tabs(2, 0), "a blank tab opened by the user stays in front");
        assert!(keeps_start_tabs(1, 1), "a tab opened with an address stays in front");
        assert!(keeps_start_tabs(3, 2));
    }

    #[test]
    fn pristine_and_restorable_urls() {
        for u in ["", "about:blank", "chrome://newtab/", "chrome://new-tab-page/", "chrome-untrusted://new-tab-page/x"] {
            assert!(is_pristine(u) && !restorable(u), "{u}");
        }
        assert!(restorable("https://a.com/") && restorable("chrome://settings/") && restorable("tabripple://archive/"));
        assert!(!restorable("devtools://devtools/bundled/x.html") && !restorable("chrome-error://chromewebdata/"));
    }

    #[test]
    fn active_and_non_http_tabs_open_live_and_the_rest_as_frozen_pages() {
        assert_eq!(open_url(B, &tab("https://a.com/", true, Some("c1")), true), "https://a.com/");
        assert_eq!(open_url(B, &tab("chrome://settings/", false, None), false), "chrome://settings/");
        let frozen = open_url(B, &tab("https://b.com/x", false, Some("c1")), true);
        assert_eq!(frozen, frozen_url::build(B, "c1", "https://b.com/x"));
        // 복사본이 디스크에 없으면 자리표시 화면(주소·제목이 실린다)
        let lazy = frozen_url::parse(B, &open_url(B, &tab("https://b.com/x", false, Some("gone")), false)).unwrap();
        assert!(lazy.lazy && lazy.orig.as_deref() == Some("https://b.com/x") && lazy.title.as_deref() == Some("제목"));
        let lazy2 = frozen_url::parse(B, &open_url(B, &tab("https://b.com/x", false, None), true)).unwrap();
        assert!(lazy2.lazy);
    }

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("trcore-sink-{tag}-{}.json", new_id()))
    }

    /// 세션 파일을 풀어 읽는다.
    fn read(v: &Vault, path: &Path) -> String {
        match v.read(path, LABEL) {
            crate::vault::Loaded::Opened(b) => String::from_utf8(b).unwrap(),
            other => panic!("session file not readable: {other:?}"),
        }
    }

    /// 평소 저장이 낡은 내용을 찍어 둔 채 느려도(주입한 지연), 그 사이에 시작한 마지막 저장이 파일에 남는다.
    #[test]
    fn the_final_snapshot_wins_over_a_slow_periodic_save() {
        let path = temp_file("race");
        let v = Vault::default();
        let sink = Arc::new(SessionSink::default());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let periodic = {
            let (sink, path, v) = (sink.clone(), path.clone(), v.clone());
            std::thread::spawn(move || {
                sink.save(&v, &path, || {
                    let stale = "stale".to_string();
                    started_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(300));
                    Some(stale)
                });
            })
        };
        started_rx.recv().unwrap();
        // 평소 저장이 잠금을 쥔 채 느리다: 마지막 저장은 기다렸다가 그 뒤에 쓴다
        sink.finish(&v, &path, || Some("final".into()));
        periodic.join().unwrap();
        assert_eq!(read(&v, &path), "final");
        assert!(sink.is_closed());
        let _ = std::fs::remove_file(path);
    }

    /// 마지막 저장 뒤에 도착한 평소 저장은 찍지도 쓰지도 않고, 종료 중 다시 불린 마지막 저장은 덮어쓰지 않는다.
    #[test]
    fn nothing_is_written_after_the_final_save_until_the_quit_is_cancelled() {
        let path = temp_file("closed");
        let v = Vault::default();
        let sink = SessionSink::default();
        sink.save(&v, &path, || Some("a".into()));
        sink.finish(&v, &path, || Some("b".into()));
        let mut snapped = false;
        sink.save(&v, &path, || {
            snapped = true;
            Some("late".into())
        });
        sink.finish(&v, &path, || Some("shrunk".into()));
        assert!(!snapped, "a closed sink must not even take a snapshot");
        assert_eq!(read(&v, &path), "b");
        // 종료가 취소되면 다시 쓴다, 그리고 다음 종료의 마지막 저장은 그때 상태다
        assert!(sink.reopen() && !sink.reopen());
        sink.save(&v, &path, || Some("c".into()));
        assert_eq!(read(&v, &path), "c");
        sink.finish(&v, &path, || Some("d".into()));
        assert_eq!(read(&v, &path), "d");
        let _ = std::fs::remove_file(path);
    }

    /// 주기 저장은 탭 구성이 바뀐 것은 곧바로 쓰고, 스크롤 자리·창 위치만 바뀐 것은 10초에 한 번만 쓴다. 미룬 것은 마지막 저장이 쓴다.
    #[test]
    fn periodic_saves_write_tab_changes_at_once_and_batch_scroll_only_changes() {
        let path = temp_file("batched");
        let v = Vault::default();
        let sink = SessionSink::default();
        sink.save_batched(&v, &path, 1_000, || Some(("a@0".into(), "a".into())));
        sink.save_batched(&v, &path, 2_000, || Some(("a@100".into(), "a".into())));
        assert_eq!(read(&v, &path), "a@0", "a scroll-only change waits");
        sink.save_batched(&v, &path, 3_000, || Some(("ab@100".into(), "ab".into())));
        assert_eq!(read(&v, &path), "ab@100", "an opened tab is written at once");
        sink.save_batched(&v, &path, 4_000, || Some(("ab@200".into(), "ab".into())));
        assert_eq!(read(&v, &path), "ab@100");
        sink.save_batched(&v, &path, 13_000, || Some(("ab@300".into(), "ab".into())));
        assert_eq!(read(&v, &path), "ab@300", "written once the batching interval has passed");
        sink.save_batched(&v, &path, 14_000, || Some(("ab@400".into(), "ab".into())));
        sink.finish(&v, &path, || Some("ab@400".into()));
        assert_eq!(read(&v, &path), "ab@400", "the final save writes what was held back");
        let _ = std::fs::remove_file(path);
    }

    /// 주기 저장 뒤 다른 길(탭을 닫은 저장 등)이 다른 구성을 썼으면, 주기 저장의 구성이 예전으로 돌아온 것은 스크롤만 바뀐 것이 아니다: 곧바로 쓴다.
    #[test]
    fn a_periodic_save_compares_against_what_any_save_wrote_last() {
        let path = temp_file("batched-other");
        let v = Vault::default();
        let sink = SessionSink::default();
        sink.save_batched(&v, &path, 1_000, || Some(("sel1@0".into(), "sel1".into())));
        sink.save(&v, &path, || Some("sel2@0".into()));
        sink.save_batched(&v, &path, 2_000, || Some(("sel1@0".into(), "sel1".into())));
        assert_eq!(read(&v, &path), "sel1@0", "the selection went back to tab 1: written at once");
        let _ = std::fs::remove_file(path);
    }

    /// 키 없이 끝내기가 시작되면 마지막 저장은 아무것도 쓰지 못한 채 창구를 닫는다. 그 뒤(종료 중) 키체인 다시 시도가 성공해도 평소 저장은 거절되지만,
    /// 닫힌 뒤에도 쓰는 길(`write_closed`)은 마지막 세션을 쓰고 계속 닫힌 채로 있다.
    #[test]
    fn a_final_session_can_be_written_after_the_key_arrives_during_quit() {
        let path = temp_file("late-final");
        let v = Vault::open(&crate::vault::Unavailable("denied"));
        let sink = SessionSink::default();
        sink.finish(&v, &path, || Some("quit snapshot".into()));
        assert!(sink.is_closed() && !path.exists(), "nothing can be written without the key");
        assert!(v.retry_held(&crate::vault::tests::FixedKey([6; crate::vault::KEY_LEN])));
        v.release_writes();
        sink.save(&v, &path, || Some("periodic".into()));
        assert!(!path.exists(), "the closed sink rejects the periodic save");
        sink.write_closed(&v, &path, |_| Some("quit snapshot".into()));
        assert_eq!(read(&v, &path), "quit snapshot");
        assert!(sink.is_closed());
        // 같은 내용은 다시 쓰지 않고, 바뀐 내용은 닫혀 있어도 쓴다
        sink.write_closed(&v, &path, |_| Some("quit snapshot 2".into()));
        assert_eq!(read(&v, &path), "quit snapshot 2");
        // 쓸 것이 없으면(탭이 없다) 파일을 건드리지 않는다
        sink.write_closed(&v, &path, |_| None);
        assert_eq!(read(&v, &path), "quit snapshot 2");
        let _ = std::fs::remove_file(path);
    }

    /// 키 없이 시작한 끝내기의 마지막 저장은 쓰지 못한 내용을 쥐고 있고, 키를 늦게 받으면 그 뒤 닫힌 탭으로 줄어든 상태가 아니라 쥐고 있던 내용을 쓴다.
    /// (키 없이 시작해 이탈 확인 창이 뜨는 탭을 열고 끝내기 → "나가기" → 키체인 다시 시도: 그 탭이 사라지던 결함)
    #[test]
    fn the_final_snapshot_taken_at_quit_start_is_written_after_a_late_key() {
        let path = temp_file("held");
        let v = Vault::open(&crate::vault::Unavailable("denied"));
        let sink = SessionSink::default();
        sink.finish(&v, &path, || Some("two tabs".into()));
        assert!(!path.exists());
        assert!(v.retry_held(&crate::vault::tests::FixedKey([6; crate::vault::KEY_LEN])));
        v.release_writes();
        // 키를 받은 시점의 탭 표는 하나로 줄었다(나머지는 종료로 닫혔다): 쓰는 쪽은 쥔 내용이 있으면 그것을 쓴다
        sink.write_closed(&v, &path, |held| {
            assert_eq!(held, Some("two tabs"));
            held.map(String::from)
        });
        assert_eq!(read(&v, &path), "two tabs");
        // 쓴 뒤에는 쥔 것이 없다
        sink.write_closed(&v, &path, |held| {
            assert_eq!(held, None);
            None
        });
        // 종료가 취소되면 쥔 내용을 버린다: 다음 종료가 그때의 탭을 새로 찍는다
        let again = SessionSink::default();
        let none = Vault::open(&crate::vault::Unavailable("denied"));
        again.finish(&none, &path, || Some("stale".into()));
        assert!(again.reopen());
        again.write_closed(&v, &path, |held| {
            assert_eq!(held, None, "a cancelled quit must not leave its snapshot behind");
            None
        });
        let _ = std::fs::remove_file(path);
    }

    /// 쥔 마지막 세션에 키를 받은 뒤 새로 이어 적게 된 옛 탭을 더하되, 이미 들어 있는 탭은 겹쳐 더하지 않는다.
    #[test]
    fn late_carried_tabs_join_the_held_snapshot_once() {
        let held = SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://a.com/", true, None), tab("https://carried.com/", false, None)], ..Default::default() }] };
        let carried = [Carried { previous: None, tid: None, tab: tab("https://carried.com/", false, None) }, Carried { previous: None, tid: None, tab: tab("https://old.com/", false, None) }];
        let out: SavedSession = serde_json::from_str(&with_late_carried(&serde_json::to_string(&held).unwrap(), &carried).unwrap()).unwrap();
        let urls: Vec<&str> = out.windows.iter().flat_map(|w| w.tabs.iter().map(|t| t.url.as_str())).collect();
        assert_eq!(urls, ["https://a.com/", "https://carried.com/", "https://old.com/"]);
        assert!(with_late_carried("not json", &carried).is_none());
    }

    /// 이어 적는 탭이 쥔 세션의 탭과 같은 주소면 활성 여부·제목·스크롤이 달라도 겹쳐 더하지 않는다(복원이 "이미 열려 있다"고 보는 기준).
    /// 같은 주소가 쥔 쪽에 하나뿐이면 이어 적는 같은 주소 둘 중 하나만 짝이 되고, 나머지는 더한다.
    #[test]
    fn late_carried_tabs_match_the_held_snapshot_by_address_not_by_equality() {
        let mut held_a = tab("https://a.com/", true, None);
        held_a.title = "열려 있던 제목".into();
        held_a.scroll = Some((0, 120));
        let held = SavedSession { windows: vec![SavedWindow { tabs: vec![held_a, tab("https://b.com/", false, None)], ..Default::default() }] };
        let carried = [Carried { previous: None, tid: None, tab: tab("https://a.com/", false, None) }, Carried { previous: None, tid: None, tab: tab("https://a.com/", false, None) }, Carried { previous: None, tid: None, tab: tab("https://old.com/", false, None) }];
        let out: SavedSession = serde_json::from_str(&with_late_carried(&serde_json::to_string(&held).unwrap(), &carried).unwrap()).unwrap();
        let urls: Vec<&str> = out.windows.iter().flat_map(|w| w.tabs.iter().map(|t| t.url.as_str())).collect();
        assert_eq!(urls, ["https://a.com/", "https://b.com/", "https://a.com/", "https://old.com/"]);
        assert!(out.windows[0].tabs[0].active, "the held tab keeps its own state");
    }

    /// 키를 늦게 받아 합치는 중에 시작된 끝내기의 마지막 저장은 쓰지 않고 그 순간의 모습을 쥐며, 합치기가 끝나면 그 모습을 쓴다.
    /// (합치는 중에는 저장 허용이 내려가 있어 쥐지 않고 지나가면, 합치기 뒤에 닫힌 탭으로 줄어든 탭 표를 쓰던 결함)
    #[test]
    fn a_final_save_during_the_merge_holds_its_snapshot_and_the_merge_end_writes_it() {
        let path = temp_file("merge-final");
        let v = Vault::default();
        let ready = AtomicBool::new(true);
        let sink = SessionSink::default();
        sink.save(&v, &path, || Some("before".into()));
        assert!(sink.begin_merge(&ready) && !ready.load(Ordering::SeqCst));
        // 합치는 중의 끝내기: 쓰지 않는다(쓰기가 열려 있어도). 쥐고 닫는다
        sink.finish_with(&v, &path, |merging| {
            assert!(merging);
            Some("two tabs".into())
        });
        assert!(sink.is_closed());
        assert_eq!(read(&v, &path), "before", "the merge is not done: the old session stays");
        // 합치기가 끝났다: 저장 허용이 돌아오고, 쥔 모습이 쓰인다(그 사이 줄어든 탭 표가 아니라)
        sink.end_merge(&v, &path, &ready, true, |closed, held| {
            assert!(closed && ready.load(Ordering::SeqCst));
            assert_eq!(held, Some("two tabs"));
            held.map(String::from)
        });
        assert_eq!(read(&v, &path), "two tabs");
        // 복원이 아직 돌지 않아 허용돼 있지 않았다면 합치는 중이 아니다: 끝내기는 평소처럼 지나가고 허용도 올리지 않는다
        let (ready2, sink2) = (AtomicBool::new(false), SessionSink::default());
        assert!(!sink2.begin_merge(&ready2));
        sink2.finish_with(&v, &path, |merging| {
            assert!(!merging);
            None
        });
        sink2.end_merge(&v, &path, &ready2, false, |_, held| {
            assert_eq!(held, None);
            None
        });
        assert!(!ready2.load(Ordering::SeqCst));
        let _ = std::fs::remove_file(path);
    }

    /// 마지막 저장이 쓰기 오류(디스크가 가득 찼다 등)로 실패하면 실패로 남고, 끝내기 시작 순간의 모습을 쥔다. 다시 쓰기는 그 모습을 쓴다(그 뒤 닫힌 탭으로 줄어든 탭 표가 아니다).
    /// 예전에는 실패가 메모리에만 남은 채 끝내기가 저장된 것으로 보고 끝나, 다음 실행에 마지막 변경이 경고 없이 빠졌다.
    /// 키가 없어 쓰지 않은 것은 쓰기 오류가 아니다(키체인 경고가 따로 묻는다). 종료가 취소되면 표지와 쥔 내용을 버린다.
    #[test]
    fn a_failed_final_write_is_reported_and_retried_with_the_quit_snapshot() {
        let v = Vault::default();
        let good = temp_file("final-retry");
        let bad = std::env::temp_dir().join(format!("trcore-no-such-dir-{}", new_id())).join("session.json");
        let sink = SessionSink::default();
        sink.finish(&v, &bad, || Some("at quit".into()));
        assert!(sink.is_closed() && sink.write_failed(), "the failed final write is reported");
        // 같은 오류가 이어지면 다시 쓰기도 실패하고 표지는 남는다
        assert!(!sink.write_closed(&v, &bad, |held| held.map(str::to_owned)));
        assert!(sink.write_failed());
        // 공간이 생겼다: 끝내기 시작 순간의 모습이 쓰인다
        assert!(sink.write_closed(&v, &good, |held| {
            assert_eq!(held, Some("at quit"), "the quit snapshot is what is retried");
            held.map(str::to_owned)
        }));
        assert!(!sink.write_failed());
        assert_eq!(read(&v, &good), "at quit");
        // 키가 없어 쓰지 않은 마지막 저장은 쓰기 오류가 아니다
        let keyless = SessionSink::default();
        keyless.finish(&Vault::memory_only(), &good, || Some("no key".into()));
        assert!(keyless.is_closed() && !keyless.write_failed());
        // 종료가 취소되면 실패 표지도 쥔 내용도 버린다
        let cancelled = SessionSink::default();
        cancelled.finish(&v, &bad, || Some("x".into()));
        assert!(cancelled.write_failed());
        assert!(cancelled.reopen());
        assert!(!cancelled.write_failed());
        assert!(cancelled.write_closed(&v, &good, |held| {
            assert_eq!(held, None);
            None
        }));
        let _ = std::fs::remove_file(good);
    }

    /// 끝나는 중(닫혔다)이면 평소 저장과 다시 불린 마지막 저장은 잠금을 기다리지 않고 곧바로 그만둔다: 마지막 세션을 다시 쓰는 쪽이 멈춘 디스크에 걸려
    /// 잠금을 쥐고 있어도 런타임의 일꾼이 막히지 않는다(예전에는 막혀서 다시 쓰기의 한도 시간도 끝나지 않았다).
    #[test]
    fn saves_after_the_quit_do_not_wait_on_a_stalled_writer() {
        let v = Vault::default();
        let path = temp_file("stalled");
        let sink = Arc::new(SessionSink::default());
        sink.finish(&v, &path, || Some("quit".into()));
        // 멈춘 다시 쓰기가 잠금을 쥐고 있다
        let held = sink.last.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (s, p, vv) = (sink.clone(), path.clone(), v.clone());
        std::thread::spawn(move || {
            s.save(&vv, &p, || Some("periodic".into()));
            s.finish(&vv, &p, || Some("again".into()));
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "a save during the quit waited on the stalled writer");
        drop(held);
        assert_eq!(read(&v, &path), "quit");
        let _ = std::fs::remove_file(path);
    }

    /// 합치기를 끝내며 세션을 쓰지 못하면(디스크가 가득 찼다 등) 쓴 것으로 알리지 않는다: 앱이 "세션 저장 안 됨" 표지를 지우고
    /// 다음 실행이 크로미움의 유일한 세션을 치우던 결함.
    #[test]
    fn end_merge_reports_whether_the_session_was_actually_written() {
        let v = Vault::default();
        let good = temp_file("merge-ok");
        let bad = std::env::temp_dir().join(format!("trcore-no-such-dir-{}", new_id())).join("session.json");
        let (ready, sink) = (AtomicBool::new(false), SessionSink::default());
        assert!(!sink.end_merge(&v, &bad, &ready, true, |_, _| Some("tabs".into())), "the write failed");
        assert!(sink.end_merge(&v, &good, &ready, true, |_, _| Some("tabs".into())), "the write succeeded");
        assert!(sink.end_merge(&v, &good, &ready, true, |_, _| Some("tabs".into())), "the same content is already on disk");
        assert!(sink.end_merge(&v, &good, &ready, true, |_, _| None), "nothing to write");
        assert!(sink.begin_merge(&ready));
        sink.finish(&v, &good, || Some("before merge".into()));
        assert!(!sink.end_merge(&Vault::memory_only(), &good, &ready, true, |_, _| Some("merged".into())));
        assert!(!sink.write_failed(), "blocked writes use the keychain guard, not the I/O warning");
        assert_eq!(read(&v, &good), "tabs");
        assert_eq!(sink.held.lock().unwrap().as_deref(), Some("merged"));
        let _ = std::fs::remove_file(good);
    }

    /// 세션 파일을 실제로 쓴 저장은 모두 알린다(평소 저장 포함). 키가 없어 쓰지 못했거나 쓰기에 실패하면 알리지 않는다.
    #[test]
    fn every_successful_session_write_is_announced_and_failed_ones_are_not() {
        use std::sync::atomic::AtomicUsize;
        let n = Arc::new(AtomicUsize::new(0));
        let sink = SessionSink::default();
        let count = n.clone();
        sink.set_written_hook(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let v = Vault::default();
        let good = temp_file("announce");
        let bad = std::env::temp_dir().join(format!("trcore-no-such-dir-{}", new_id())).join("session.json");
        // 쓰기가 실패한 뒤에 성공한 평소 저장(자동 저장)이 알린다
        sink.save(&v, &bad, || Some("a".into()));
        assert_eq!(n.load(Ordering::SeqCst), 0, "failed write");
        sink.save(&v, &good, || Some("a".into()));
        assert_eq!(n.load(Ordering::SeqCst), 1, "autosave write");
        sink.save(&v, &good, || Some("a".into()));
        assert_eq!(n.load(Ordering::SeqCst), 1, "same content is not rewritten");
        // 키가 없는 금고는 쓰지 못하니 알리지 않는다
        sink.save(&Vault::memory_only(), &good, || Some("b".into()));
        assert_eq!(n.load(Ordering::SeqCst), 1, "no key");
        let ready = AtomicBool::new(false);
        assert!(sink.end_merge(&v, &good, &ready, true, |_, _| Some("c".into())));
        assert_eq!(n.load(Ordering::SeqCst), 2, "merge write");
        sink.write_closed(&v, &good, |_| Some("d".into()));
        assert_eq!(n.load(Ordering::SeqCst), 3, "write_closed");
        sink.finish(&v, &good, || Some("e".into()));
        assert_eq!(n.load(Ordering::SeqCst), 4, "final save");
        let _ = std::fs::remove_file(good);
    }

    #[test]
    fn session_round_trips_and_lists_copies() {
        let s = SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://a.com/", true, None), tab("https://b.com/", false, Some("c9"))], ..Default::default() }] };
        let path = std::env::temp_dir().join(format!("trcore-session-{}.json", new_id()));
        let v = Vault::default();
        SessionSink::default().save(&v, &path, || serde_json::to_string(&s).ok());
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"a.com") && !raw.windows(6).any(|w| w == "제목".as_bytes()));
        assert_eq!(crate::vault::tests::mode(&path), 0o600);
        let back = load(&v, &path).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.copies(), HashSet::from(["c9".to_string()]));
        assert!(load(&v, &path.with_extension("none")).is_none());
        let _ = std::fs::remove_file(path);
    }

    /// 복원이 "이미 열려 있다"고 보는 저장된 탭 번호들(`do_restore`와 같은 순서: 세션에 적히는 탭만 모아 맞춘다).
    fn already_open(st: &crate::controller::State, saved: &SavedWindow) -> HashSet<(usize, usize)> {
        let urls: Vec<String> = persisted_tabs(st).iter().map(|t| t.url.clone()).collect();
        match_open(&[saved], &urls)
    }

    fn saved_abc() -> SavedWindow {
        SavedWindow { tabs: vec![tab("https://a.com/", true, None), tab("https://b.com/", false, None), tab("https://c.com/", false, None)], ..Default::default() }
    }

    /// 시크릿 탭이 저장된 주소와 같아도 그 저장된 탭의 복원을 막지 않는다(시크릿 탭은 세션에 적히지 않아 A가 영영 빠진다).
    #[test]
    fn an_incognito_tab_does_not_count_as_the_saved_tab_being_open() {
        let mut st = crate::controller::State::default();
        st.tabs.upsert("p1", "https://a.com/", "A", None, 1);
        st.private.insert("p1".into());
        assert!(already_open(&st, &saved_abc()).is_empty(), "saved A must still be restored");
    }

    /// 에이전트 작업공간의 탭(과 그 탭이 연 탭)도 마찬가지다.
    #[test]
    fn an_agent_tab_does_not_count_as_the_saved_tab_being_open() {
        let mut st = crate::controller::State::default();
        st.tabs.upsert("g1", "https://b.com/", "B", None, 1);
        st.tabs.upsert("g2", "https://a.com/", "A", Some("g1"), 2); // 에이전트 탭이 연 탭
        st.no_session.insert("g1".into());
        assert!(already_open(&st, &saved_abc()).is_empty(), "saved A and B must still be restored");
    }

    /// 작업공간 탭이 연 탭이라도 사용자가 자기 창으로 옮겨 가져가면(`return_to_session`) 사용자의 탭이다: 세션에 들고, 그 탭이 연 탭도 그렇다.
    #[test]
    fn a_tab_the_user_took_from_a_workspace_is_saved_again_with_what_it_opens() {
        let mut st = crate::controller::State::default();
        st.tabs.upsert("g1", "https://b.com/", "B", None, 1);
        st.tabs.upsert("g2", "https://a.com/", "A", Some("g1"), 2);
        st.tabs.upsert("g3", "https://c.com/", "C", Some("g2"), 3);
        st.no_session.insert("g1".into());
        assert!(kept_out(&st, st.tabs.get("g2").unwrap()), "an agent tab's popup stays out");
        st.user_taken.insert("g2".into());
        assert!(!kept_out(&st, st.tabs.get("g2").unwrap()), "taken by the user");
        assert!(!kept_out(&st, st.tabs.get("g3").unwrap()), "opened by a tab the user took");
        assert!(kept_out(&st, st.tabs.get("g1").unwrap()), "the workspace tab itself stays out");
    }

    /// 평범한 열린 탭은 그대로 겹쳐 열지 않게 막는다. 시크릿 탭이 섞여 있어도 평범한 탭만 센다.
    #[test]
    fn a_normal_open_tab_still_prevents_a_duplicate() {
        let mut st = crate::controller::State::default();
        st.tabs.upsert("n1", "https://a.com/", "A", None, 1);
        st.tabs.upsert("p1", "https://b.com/", "B", None, 2);
        st.private.insert("p1".into());
        assert_eq!(already_open(&st, &saved_abc()), HashSet::from([(0, 0)]));
    }

    /// 옛 판의 평문 세션은 읽히고 그 자리에서 암호화된다. 키가 없는 실행은 읽은 뒤 평문을 지우고, 그 뒤로 세션을 쓰지 않는다.
    /// 키가 없는 실행이 만난 암호 세션은 지우지 않는다.
    #[test]
    fn plaintext_session_is_migrated_and_a_keyless_run_writes_nothing() {
        let s = SavedSession { windows: vec![SavedWindow { tabs: vec![tab("https://old.example/zq-marker", true, None)], ..Default::default() }] };
        let plain = serde_json::to_vec(&s).unwrap();
        let path = temp_file("legacy");
        std::fs::write(&path, &plain).unwrap();
        let v = Vault::default();
        assert_eq!(load(&v, &path).unwrap(), s);
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(b"TRV1") && !raw.windows(9).any(|w| w == b"zq-marker"));
        assert_eq!(load(&v, &path).unwrap(), s);

        let none = Vault::open(&crate::vault::Unavailable("keychain access denied"));
        let sealed = std::fs::read(&path).unwrap();
        assert!(load(&none, &path).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), sealed, "an encrypted session must survive a keyless run");
        let sink = SessionSink::default();
        sink.save(&none, &path, || Some("{\"windows\":[]}".into()));
        sink.finish(&none, &path, || Some("{\"windows\":[]}".into()));
        assert_eq!(std::fs::read(&path).unwrap(), sealed);

        std::fs::write(&path, &plain).unwrap();
        assert_eq!(load(&none, &path).unwrap(), s);
        assert!(!path.exists(), "plaintext must not stay on disk when there is no key");
    }

    fn nav(url: &str, post: bool) -> SavedNav {
        SavedNav { url: url.into(), title: format!("t {url}"), post }
    }

    /// 기록이 있으면 현재 항목은 `current`로, 나머지는 자리표시 화면으로 쌓고 현재 자리를 돌려준다. 기록이 없거나 현재 항목과 어긋나면 `current` 하나뿐이다.
    #[test]
    fn restore_sequence_builds_placeholders_around_the_current_entry() {
        let mut t = tab("https://b.com/", true, None);
        t.history = vec![nav("https://a.com/", false), nav("https://b.com/", false), nav("https://c.com/", true)];
        t.index = 1;
        let (urls, cur) = restore_sequence(B, &t, "https://b.com/");
        assert_eq!((urls.len(), cur), (3, 1));
        assert_eq!(urls[1], "https://b.com/");
        let first = frozen_url::parse(B, &urls[0]).unwrap();
        assert!(first.lazy && !first.post && first.orig.as_deref() == Some("https://a.com/"));
        let last = frozen_url::parse(B, &urls[2]).unwrap();
        assert!(last.lazy && last.post, "a POST entry stays a held placeholder");
        // 현재 항목 주소가 탭 주소와 다르면(낡은 기록) 믿지 않는다
        t.url = "https://x.com/".into();
        assert_eq!(restore_sequence(B, &t, "https://x.com/"), (vec!["https://x.com/".to_string()], 0));
        // 기록이 없는 옛 세션
        assert_eq!(restore_sequence(B, &tab("https://a.com/", false, None), "https://a.com/").1, 0);
    }

    fn urls_of(h: &[SavedNav]) -> Vec<&str> {
        h.iter().map(|n| n.url.as_str()).collect()
    }

    /// 읽어 둔 기록이 탭의 지금 주소보다 낡았어도 기록 전체를 버리지 않는다: 새로 이동했으면 덧붙이고(앞으로 가기 항목은 버린다), 기록 안의 항목으로 돌아갔으면 그 항목이 현재다.
    #[test]
    fn a_stale_history_is_brought_up_to_the_current_address_not_discarded() {
        let h = vec![nav("https://a/", false), nav("https://b/", false), nav("https://c/", false)];
        // 같다: 그대로
        assert_eq!(reconcile_history(&h, 2, "https://c/", "t", false), (h.clone(), 2));
        // 새로 이동했다(읽은 뒤에 d로 갔다)
        let (out, i) = reconcile_history(&h, 2, "https://d/", "D", false);
        assert_eq!((urls_of(&out), i), (vec!["https://a/", "https://b/", "https://c/", "https://d/"], 3));
        assert_eq!(out[3].title, "D");
        // 뒤로 가기 항목이 있던 상태에서 새 이동: 앞으로 가기 항목이 사라진다
        let (out, i) = reconcile_history(&h, 1, "https://z/", "Z", true);
        assert_eq!((urls_of(&out), i), (vec!["https://a/", "https://b/", "https://z/"], 2));
        assert!(out[2].post, "the new entry keeps the POST protection of the page");
        // 기록 안의 다른 항목으로 돌아갔다(뒤로 가기): 그 항목이 현재, 항목은 그대로
        assert_eq!(reconcile_history(&h, 2, "https://a/", "t", false), (h.clone(), 0));
        // 같은 주소가 여럿이면 읽어 둔 자리에 가까운 쪽
        let dup = vec![nav("https://a/", false), nav("https://b/", false), nav("https://a/", false)];
        assert_eq!(reconcile_history(&dup, 1, "https://a/", "t", false).1, 0);
        assert_eq!(reconcile_history(&dup, 2, "https://a/", "t", false).1, 2);
        // 상한을 넘으면 앞쪽부터 잘리고 현재는 마지막
        let long: Vec<SavedNav> = (0..HISTORY_CAP).map(|i| nav(&format!("https://x/{i}"), false)).collect();
        let (out, i) = reconcile_history(&long, HISTORY_CAP - 1, "https://new/", "n", false);
        assert_eq!((out.len(), i, out[i].url.as_str(), out[0].url.as_str()), (HISTORY_CAP, HISTORY_CAP - 1, "https://new/", "https://x/1"));
        // 기록이 없으면 없다
        assert_eq!(reconcile_history(&[], 0, "https://a/", "t", false), (Vec::new(), 0));
    }

    /// 고정할 탭과 그룹을 뽑는다: 고정한 탭은 그룹에 넣지 않고, 만들지 못한 탭은 건너뛰고, 비는 그룹은 만들지 않는다.
    #[test]
    fn restore_plan_pins_and_groups_only_what_was_made() {
        let mut pinned = tab("https://p.com/", false, None);
        pinned.pinned = true;
        pinned.group = Some(0);
        let mut g0 = tab("https://g0.com/", false, None);
        g0.group = Some(0);
        let mut g1 = tab("https://g1.com/", false, None);
        g1.group = Some(1);
        let w = SavedWindow {
            tabs: vec![pinned, g0, g1, tab("https://plain.com/", false, None)],
            groups: vec![SavedGroup { title: "Reading".into(), color: "purple".into(), collapsed: true }, SavedGroup { title: "Gone".into(), color: "red".into(), collapsed: false }],
            bounds: None,
        };
        // 세 번째 탭(g1)은 만들지 못했다
        let made = vec![(0, 0, "a".to_string()), (0, 1, "b".to_string()), (0, 3, "d".to_string())];
        let plan = restore_plan(&[&w], &made);
        assert_eq!(plan.pins, ["a"]);
        assert_eq!(plan.groups.len(), 1, "a group without any made tab is not created");
        assert_eq!((plan.groups[0].title.as_str(), plan.groups[0].collapsed, plan.groups[0].targets.clone()), ("Reading", true, vec!["b".to_string()]));
    }

    /// 둘째 창의 가운데 탭들이 첫 창에 열렸다(2026-11-25 제보의 모양): 둘째 창에서 만든 탭을 모두 저장된 차례대로 제 창으로 옮긴다.
    /// 모두 제 창에 있는 창, 제 창을 모르는 창, 든 창을 모르는 탭은 옮기지 않는다.
    #[test]
    fn tabs_restored_into_the_wrong_window_are_moved_back_in_saved_order() {
        let id = |s: &str| s.to_string();
        // 저장된 창 0: 탭 3개, 창 1: 탭 5개(1번은 이미 열려 있어 만들지 않았다). 만든 순서와 저장된 차례가 다르게 섞여 있어도 차례는 저장된 차례다
        let made = vec![(0, 0, id("a0")), (0, 1, id("a1")), (0, 2, id("a2")), (1, 0, id("b0")), (1, 3, id("b3")), (1, 2, id("b2")), (1, 4, id("b4"))];
        let homes = [Some(10), Some(20)];
        type Windows = std::collections::HashMap<String, i64>;
        let windows_of = |pairs: &[(&str, i64)]| -> Windows { pairs.iter().map(|(k, w)| (k.to_string(), *w)).collect() };
        let landed = windows_of(&[("a0", 10), ("a1", 10), ("a2", 10), ("b0", 20), ("b2", 10), ("b3", 10), ("b4", 20)]);
        let moves = stray_moves(&made, &homes, &landed, &landed);
        // 기준 탭은 지금 제 창에 든 탭(b0, b4)이다
        let want = crate::bridge::PlanMove { window: 20, anchors: vec![id("b0"), id("b4")], targets: vec![id("b0"), id("b2"), id("b3"), id("b4")] };
        assert_eq!(moves, vec![want.clone()]);
        // 모두 제 창에 있으면 아무것도 옮기지 않는다
        let fine: Windows = made.iter().map(|(w, _, t)| (t.clone(), if *w == 0 { 10 } else { 20 })).collect();
        assert!(stray_moves(&made, &homes, &fine, &fine).is_empty());
        // 제 창을 모르는 창, 든 창을 모르는 탭은 건드리지 않는다
        assert!(stray_moves(&made, &[Some(10), None], &landed, &landed).is_empty());
        let unknown: Windows = landed.clone().into_iter().filter(|(k, _)| !k.starts_with('b') || k == "b0").collect();
        assert!(stray_moves(&made, &homes, &unknown, &landed).is_empty());
        // 계획은 옮기기를 확장에 넘긴다(옮길 것이 없으면 그 칸을 싣지 않는다)
        let plan = crate::bridge::Plan { moves, ..Default::default() };
        assert!(serde_json::to_string(&plan).unwrap().starts_with(r#"{"moves":[{"window":20,"anchors":["b0","b4"],"targets":["b0","b2","b3","b4"]}]"#));
        assert!(!serde_json::to_string(&crate::bridge::Plan::default()).unwrap().contains("moves"));

        // 레드팀 지적: 복원 중에 사용자가 기준 탭(b0)을 첫 창으로 끌어 갔다. 옮겨 갈 곳은 계획할 때의 제 창(20)이고, b0은 사용자가 둔 자리에 남는다.
        // 예전에는 기준 탭이 지금 든 창(10)으로 둘째 창의 탭을 모두 옮겨 둘째 창이 닫혔다
        let dragged = windows_of(&[("b0", 10), ("b2", 10), ("b3", 10), ("b4", 20)]);
        let m = stray_moves(&made, &homes, &landed, &dragged);
        assert_eq!(m, vec![crate::bridge::PlanMove { window: 20, anchors: vec![id("b4")], targets: vec![id("b2"), id("b3"), id("b4")] }]);
        // 제 창에 남은 탭을 모두 끌어 갔으면(제 창이 닫혔을 수 있다) 제 창이 그대로인지 알 수 없으므로 옮기지 않는다: 끌어 간 창으로 옮기지도 않는다
        assert!(stray_moves(&made, &homes, &landed, &windows_of(&[("b0", 10), ("b2", 10), ("b3", 10), ("b4", 10)])).is_empty());
        // 잘못 간 탭을 사용자가 셋째 창으로 옮겼으면 그 탭은 두고, 닫힌 탭(지금 창을 모른다)도 뺀다. 남은 잘못 간 탭(b3)은 옮긴다
        let m = stray_moves(&made, &homes, &landed, &windows_of(&[("b0", 20), ("b2", 30), ("b3", 10)]));
        assert_eq!(m, vec![crate::bridge::PlanMove { window: 20, anchors: vec![id("b0")], targets: vec![id("b0"), id("b3")] }]);
        // 잘못 간 탭을 사용자가 이미 제 창으로 옮겼으면(그 창이 맞다) 그 자리에 둔다: 남은 잘못 간 탭이 없으면 옮기지 않는다
        assert!(stray_moves(&made, &homes, &landed, &windows_of(&[("b0", 20), ("b2", 20), ("b3", 20), ("b4", 20)])).is_empty());
        // 제 창에 든 탭이 처음부터 하나도 없으면 기준 탭이 없으므로 옮기지 않는다(짐작해 옮기지 않는다)
        let all_astray: Windows = made.iter().map(|(_, _, t)| (t.clone(), 10)).collect();
        assert!(stray_moves(&made, &homes, &all_astray, &all_astray).is_empty());
    }

    /// 닫은 탭 다시 열기: 되살리지 않고 남겨 둔 지난 세션은 크롬의 닫은 탭 목록 맨 아래에 있다. 이번 실행에서 닫은 것이 없으면 그 세션이 먼저, 있으면 그것들을 먼저 되돌린다.
    #[test]
    fn reopening_goes_to_the_previous_session_first_only_when_nothing_was_closed_this_run() {
        // 막 켰다: 지난 세션이 남아 있고 닫은 것이 없다. 크로미움 목록에 지난 실행의 찌꺼기가 있어도 지난 세션이 앞선다
        assert_eq!(reopen_plan(true, false, false), Reopen::PreviousSession);
        assert_eq!(reopen_plan(true, true, false), Reopen::PreviousSession, "stale entries of the last run must not come before the previous session");
        // 이번 실행에서 닫은 것이 있다: 크로미움이 그것을 되돌리고, 다 되돌린 뒤에 지난 세션이 열린다
        assert_eq!(reopen_plan(true, true, true), Reopen::Chromium);
        assert_eq!(reopen_plan(true, false, true), Reopen::PreviousSession);
        // 지난 세션이 없다(이어서 열기로 되살렸거나 이미 열었다): 크로미움 목록만
        assert_eq!(reopen_plan(false, true, true), Reopen::Chromium);
        assert_eq!(reopen_plan(false, true, false), Reopen::Chromium);
        assert_eq!(reopen_plan(false, false, false), Reopen::Nothing);
        assert_eq!(reopen_plan(false, false, true), Reopen::Nothing);
    }

    /// 크로미움이 닫은 탭 목록에 넣는 탭만 "이번 실행에서 닫은 것"이다: 건드리지 않은 새 탭 페이지는 넣지 않고, 다른 주소를 보였거나 고정된 탭은 넣는다.
    #[test]
    fn only_a_tab_chromium_keeps_in_its_closed_list_counts_as_closed() {
        let mut tabs = crate::tabs::TabTable::default();
        for (id, url) in [("ntp", ""), ("site", "about:blank"), ("back", "chrome://newtab/"), ("pin", "chrome://new-tab-page/")] {
            tabs.upsert(id, url, "", None, 0);
        }
        tabs.upsert("ntp", "chrome://newtab/", "", None, 0);
        tabs.upsert("site", "https://a.test/", "", None, 0);
        // 다른 주소를 보였다가 새 탭 페이지로 돌아왔다: 뒤로 갈 기록이 있다
        tabs.upsert("back", "https://b.test/", "", None, 0);
        tabs.upsert("back", "chrome://newtab/", "", None, 0);
        tabs.get_mut("pin").unwrap().pinned = true;
        let recorded = |id: &str| recorded_on_close(tabs.get(id).unwrap());
        assert!(!recorded("ntp"), "an untouched new tab page is not kept by Chromium");
        assert!(recorded("site"));
        assert!(recorded("back"));
        assert!(recorded("pin"), "a pinned new tab page is kept");
    }

    /// 새 항목이 없는 옛 세션 파일도 읽힌다(기록·그룹·창 위치 칸이 없다).
    #[test]
    fn old_session_files_without_the_new_fields_still_load() {
        let s: SavedSession = serde_json::from_str(r#"{"windows":[{"tabs":[{"url":"https://a.com/","title":"t","copy":null,"active":true,"pinned":true,"scroll":null}]}]}"#).unwrap();
        let t = &s.windows[0].tabs[0];
        assert!(t.history.is_empty() && t.group.is_none() && s.windows[0].bounds.is_none() && t.pinned);
    }
}

/// 사용자가 조종권을 쥔 작업공간의 탭은 앱을 끝낼 때 사용자 탭처럼 다룬다(`asks_user`). 에이전트가 조작하는 작업공간의 탭은 예전처럼 조용히 닫는다.
#[cfg(test)]
mod held_tests {
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    async fn until(f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        f()
    }

    /// 결함이던 경우: 끝내기의 가려내기·떠 있는 확인 창 목록이 작업공간 탭을 모두 뺐고 `close_agent_tabs`가 확인 없이 닫아서,
    /// 사용자가 직접 조작하며 입력하던 작업공간 창이 Cmd+Q에 말없이 사라졌다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quitting_treats_a_user_held_workspace_tab_like_a_user_tab() {
        let (fb, link) = FakeBrowser::new();
        fb.add_page("U1", "https://user.example/", "user");
        fb.add_page("H1", "https://held.example/", "held");
        fb.add_page("A1", "https://agent.example/", "agent");
        // 모든 페이지가 사용자가 건드린 문서이고 이탈 확인 처리기가 있다. 확인 없이 닫기는 대상을 없앤다
        let f = fb.clone();
        fb.set_hook(move |r| {
            let expr = r.params["expression"].as_str().unwrap_or("");
            match r.method.as_str() {
                "Runtime.evaluate" if expr.contains("userActivation") => Some(Reply::Ok(json!({ "result": { "type": "boolean", "value": true } }))),
                "Runtime.evaluate" if expr == "window" => Some(Reply::Ok(json!({ "result": { "type": "object", "objectId": "win" } }))),
                "DOMDebugger.getEventListeners" => Some(Reply::Ok(json!({ "listeners": [{ "type": "beforeunload" }] }))),
                "Target.closeTarget" => {
                    f.destroyed(r.params["targetId"].as_str().unwrap_or(""));
                    None
                }
                _ => None,
            }
        });
        let data = std::env::temp_dir().join(format!("trcore-held-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let s = Settings { data_dir: data, auto: false, tick_ms: 600_000, grace_ms: 3_600_000, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        assert!(until(|| ["U1", "H1", "A1"].iter().all(|id| ctl.list_tabs().iter().any(|t| t.id == *id && t.attached))).await, "attached");
        ctl.keep_out_of_session("H1");
        ctl.keep_out_of_session("A1");
        ctl.set_user_held(&["H1".to_string()]);
        assert!(!ctl.closes_quietly_on_quit("U1") && !ctl.closes_quietly_on_quit("H1") && ctl.closes_quietly_on_quit("A1"));
        // 다른 앱을 여는 이동을 들이는 탭도 같다. 모르는 탭은 들이지 않는다
        assert!(ctl.is_users_tab("U1") && ctl.is_users_tab("H1") && !ctl.is_users_tab("A1") && !ctl.is_users_tab("nope"));
        // 에이전트가 사용자 탭에서 동작하는 중과 그 직후에는 그 탭의 이동도 들이지 않는다
        let acting = ctl.agent_acting("U1");
        assert!(!ctl.is_users_tab("U1") && ctl.is_users_tab("H1"));
        drop(acting);
        assert!(!ctl.is_users_tab("U1"), "an agent's click can start the navigation just after its command returns");
        ctl.agent_clear(&["U1".to_string()]);
        assert!(ctl.is_users_tab("U1"));
        // 가려내기: 사용자 탭과 사용자가 쥔 작업공간 탭, 에이전트가 조작하는 작업공간 탭은 빼고
        let found = ctl.unload_prompt_tabs(3000).await;
        assert_eq!(found, ["U1".to_string(), "H1".to_string()]);
        // 끝내기가 시작된 뒤 뜬 확인 창: 사용자가 쥔 작업공간 탭의 것은 사용자에게 남기고, 에이전트가 조작하는 탭의 것만 떠나기로 답한다
        ctl.begin_quit();
        let (held, agent) = (ctl.session_of("H1").unwrap(), ctl.session_of("A1").unwrap());
        let unload = json!({ "type": "beforeunload", "message": "", "url": "" });
        fb.emit(Some(&held), "Page.javascriptDialogOpening", unload.clone());
        fb.emit(Some(&agent), "Page.javascriptDialogOpening", unload);
        assert!(until(|| fb.calls("Page.handleJavaScriptDialog").iter().any(|r| r.session.as_deref() == Some(agent.as_str()))).await, "the hidden window's prompt is answered");
        assert!(until(|| ctl.open_unload_prompts() == ["H1".to_string()]).await, "open prompts: {:?}", ctl.open_unload_prompts());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!fb.calls("Page.handleJavaScriptDialog").iter().any(|r| r.session.as_deref() == Some(held.as_str())), "the held tab's prompt was answered for the user");
        // 확인 없이 닫는 것은 에이전트가 조작하는 작업공간의 탭뿐이다
        ctl.close_agent_tabs();
        assert!(until(|| !ctl.list_tabs().iter().any(|t| t.id == "A1")).await);
        let closed: Vec<String> = fb.calls("Target.closeTarget").iter().map(|r| r.params["targetId"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(closed, ["A1".to_string()], "the user's tab or the held workspace tab was closed without asking");
        // 조종권이 에이전트에게 돌아가면 다시 조용히 닫는 탭이다
        ctl.set_user_held(&[]);
        assert!(ctl.closes_quietly_on_quit("H1"));
    }
}

/// 복원이 탭을 제 창에 되살리는가. 가짜 브라우저가 크로미움처럼 새 창을 만들지 않는 `Target.createTarget`을 가장 최근에 활성이던 창에 연다.
#[cfg(test)]
mod window_tests {
    use super::{SavedSession, SavedTab, SavedWindow};
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// 가짜 크로미움의 상태: 가장 최근에 활성이던 창, 다음 창 번호, 만든 탭의 (id, 주소), 탭이 지금 든 창, 사용자가 탭을 끌어 옮겼는가.
    #[derive(Default)]
    struct Sim {
        active: i64,
        next: i64,
        made: Vec<(String, String)>,
        window: HashMap<String, i64>,
        dragged: bool,
    }

    struct Run {
        ctl: Controller,
        fb: FakeBrowser,
        sim: Arc<Mutex<Sim>>,
    }

    impl Run {
        fn id_of(&self, u: &str) -> String {
            self.sim.lock().unwrap().made.iter().find(|(_, url)| url.contains(u)).map(|(id, _)| id.clone()).unwrap()
        }
        /// 컨트롤러의 탭 표에 적힌 창.
        fn window_now(&self, u: &str) -> Option<i64> {
            let id = self.id_of(u);
            self.ctl.list_tabs().into_iter().find(|t| t.id == id).map(|t| t.window_id)
        }
        /// 가짜 브라우저에서 탭이 실제로 든 창.
        fn window_in_browser(&self, u: &str) -> Option<i64> {
            let id = self.id_of(u);
            self.sim.lock().unwrap().window.get(&id).copied()
        }
        /// 확장 다리에 넘긴 (요청 번호, 옮기기 계획).
        fn moves(&self) -> Vec<(u64, Value)> {
            self.fb
                .calls("Runtime.evaluate")
                .iter()
                .filter_map(|r| r.params["expression"].as_str().and_then(|e| e.strip_prefix("self.trBridge.apply(")).map(|a| (r.id, a.trim_end_matches(')').to_string())))
                .filter_map(|(i, a)| serde_json::from_str::<String>(&a).ok().and_then(|p| serde_json::from_str::<Value>(&p).ok()).map(|p| (i, p)))
                .flat_map(|(i, p)| p["moves"].as_array().cloned().unwrap_or_default().into_iter().map(move |m| (i, m)))
                .collect()
        }
        /// 활성으로 고른 탭의 (요청 번호, 탭 id), 보낸 차례대로.
        fn activations(&self) -> Vec<(u64, String)> {
            self.fb.calls("Target.activateTarget").iter().map(|r| (r.id, r.params["targetId"].as_str().unwrap_or("").to_string())).collect()
        }
    }

    /// 창 두 개(a0~a2, b0~b4)를 되살린다. 둘째 창의 b2·b3을 만드는 동안에는 시작 창(1)이 활성이라 그 두 탭이 시작 창에 열린다.
    /// `active`: 저장된 활성 탭. `drag`: 복원이 탭을 처음 활성으로 고를 때(탭을 다 만든 뒤, 되돌리기 전) 사용자가 이 탭을 시작 창으로 끌어 간다.
    /// 가짜 확장은 `bridge.js`의 `moveHome`처럼 남아 있는 기준 탭이 모두 옮겨 갈 창에 있을 때만, 남아 있는 탭만 그 창으로 옮긴다.
    async fn restore_two_windows(active: &'static [&'static str], drag: Option<&'static str>) -> Run {
        let (fb, link) = FakeBrowser::new();
        fb.add_page("S", "about:blank", "New Tab");
        fb.set_window("S", 1);
        let sim = Arc::new(Mutex::new(Sim { active: 1, next: 2, ..Default::default() }));
        sim.lock().unwrap().window.insert("S".into(), 1);
        let (f, s) = (fb.clone(), sim.clone());
        fb.set_hook(move |r| {
            let expr = r.params["expression"].as_str().unwrap_or("");
            match r.method.as_str() {
                "Target.createTarget" => {
                    let url = r.params["url"].as_str().unwrap_or("").to_string();
                    let (id, window) = {
                        let mut s = s.lock().unwrap();
                        let id = format!("N{}", s.made.len() + 1);
                        let window = if r.params["newWindow"] == json!(true) {
                            let w = s.next;
                            s.next += 1;
                            s.active = w;
                            w
                        } else if url.contains("b2") || url.contains("b3") {
                            // 이 두 탭을 만드는 동안에는 시작 창이 활성이다(덮어 둔 시작 창을 보였다, 앱이 활성화됐다)
                            1
                        } else {
                            s.active
                        };
                        s.made.push((id.clone(), url.clone()));
                        s.window.insert(id.clone(), window);
                        (id, window)
                    };
                    f.set_window(&id, window);
                    f.created(&id, &url, "t");
                    Some(Reply::Ok(json!({ "targetId": id })))
                }
                "Target.closeTarget" => {
                    let id = r.params["targetId"].as_str().unwrap_or("");
                    s.lock().unwrap().window.remove(id);
                    f.destroyed(id);
                    None
                }
                "Target.activateTarget" => {
                    let mut s = s.lock().unwrap();
                    if let Some(u) = drag.filter(|_| !s.dragged) {
                        if let Some(id) = s.made.iter().find(|(_, url)| url.contains(u)).map(|(id, _)| id.clone()) {
                            s.window.insert(id.clone(), 1);
                            f.set_window(&id, 1);
                            s.dragged = true;
                        }
                    }
                    None
                }
                // 확장 다리: 옮기기를 흉내 낸다(`bridge.js`의 `apply`·`moveHome`)
                "Runtime.evaluate" if expr.starts_with("self.trBridge.apply(") => {
                    let arg = expr.trim_start_matches("self.trBridge.apply(").trim_end_matches(')');
                    let plan: Value = serde_json::from_str::<String>(arg).ok().and_then(|p| serde_json::from_str(&p).ok()).unwrap_or(Value::Null);
                    let mut s = s.lock().unwrap();
                    let mut failed = Vec::new();
                    for m in plan["moves"].as_array().cloned().unwrap_or_default() {
                        let to = m["window"].as_i64().unwrap_or(0);
                        let anchors: Vec<i64> = m["anchors"].as_array().into_iter().flatten().filter_map(|a| a.as_str().and_then(|a| s.window.get(a)).copied()).collect();
                        if anchors.is_empty() || anchors.iter().any(|w| *w != to) {
                            failed.push(json!(["move", to, "anchor"]));
                            continue;
                        }
                        for t in m["targets"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                            if s.window.contains_key(t) {
                                s.window.insert(t.to_string(), to);
                                f.set_window(t, to);
                            }
                        }
                    }
                    Some(Reply::Ok(json!({ "result": { "type": "string", "value": Value::Array(failed).to_string() } })))
                }
                _ => None,
            }
        });
        let data = std::env::temp_dir().join(format!("trcore-windows-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let st = Settings { data_dir: data, auto: false, tick_ms: 600_000, grace_ms: 3_600_000, ..Settings::default() };
        let ctl = Controller::start(link, st, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !ctl.list_tabs().iter().any(|t| t.id == "S" && t.attached) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // 재우지 않는 탭은 진짜 주소로 열린다(자리표시 화면이 되기를 기다리지 않는다)
        let tab = |u: &str| SavedTab { url: format!("https://{u}.example/"), title: u.into(), keep: true, active: active.contains(&u), ..Default::default() };
        let saved = SavedSession {
            windows: vec![
                SavedWindow { tabs: ["a0", "a1", "a2"].iter().map(|u| tab(u)).collect(), ..Default::default() },
                SavedWindow { tabs: ["b0", "b1", "b2", "b3", "b4"].iter().map(|u| tab(u)).collect(), ..Default::default() },
            ],
        };
        ctl.0.restore_saved(&saved).await;
        let made = sim.lock().unwrap().made.len();
        assert_eq!(made, 8, "every saved tab was opened");
        Run { ctl, fb, sim }
    }

    /// 2026-11-25 사용자 제보: 창 두 개(탭 11·8개)를 끝내고 다시 켜니 둘째 창의 가운데 탭 셋이 첫 창 끝에 붙어 있었다.
    /// 크로미움 세션 파일로 보면 둘째 창의 첫 탭은 새 창을 만들어 제 창에 들어갔고, 이어 만든 탭 몇 개는 그 창에, 몇 개는 첫 창(시작 창)에 들어갔다:
    /// 복원은 새 창을 만들지 않는 탭이 "가장 최근에 활성이던 창"에 열린다는 데 기댔는데, 복원하는 동안 시작 창이 다시 활성이 됐다.
    /// 여기서는 둘째 창의 b2·b3이 만들어질 때 시작 창이 활성이다. 고치기 전에는 b2·b3이 시작 창에 남았다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tabs_of_the_second_window_stay_in_it_when_another_window_becomes_active_during_the_restore() {
        let run = restore_two_windows(&["a0", "b0"], None).await;
        for u in ["a0", "a1", "a2"] {
            assert_eq!(run.window_now(u), Some(1), "{u} belongs to the start window");
        }
        for u in ["b0", "b1", "b2", "b3", "b4"] {
            assert_eq!(run.window_now(u), Some(2), "{u} belongs to the second window, not to the window that was active while it was opened");
        }
        // 둘째 창의 탭은 저장된 차례대로 그 창 끝으로 옮겼다(잘못 간 탭만 끝으로 보내면 b2·b3이 b4 뒤로 간다). 기준 탭은 제 창에 든 b0·b1·b4다
        let moves: Vec<Value> = run.moves().into_iter().map(|(_, m)| m).collect();
        let ids = |us: &[&str]| us.iter().map(|u| run.id_of(u)).collect::<Vec<_>>();
        assert_eq!(moves, vec![json!({ "window": 2, "anchors": ids(&["b0", "b1", "b4"]), "targets": ids(&["b0", "b1", "b2", "b3", "b4"]) })]);
    }

    /// 레드팀 지적(중간): 잘못 간 창에서 활성으로 골라 둔 탭은 제 창으로 옮겨지면 뒤 탭이 된다. 옮긴 뒤에 창마다 저장된 활성 탭을 다시 고른다
    /// (첫 창을 마지막에 골라 그 창이 맨 앞에 남는다).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_saved_active_tab_is_selected_again_after_it_was_moved_back() {
        let run = restore_two_windows(&["a0", "b2"], None).await;
        assert_eq!(run.window_now("b2"), Some(2), "b2 was moved back to its window");
        let moved_at = run.moves().first().map(|(i, _)| *i).expect("the stray tabs were moved");
        let after: Vec<String> = run.activations().into_iter().filter(|(i, _)| *i > moved_at).map(|(_, id)| id).collect();
        assert_eq!(after, vec![run.id_of("b2"), run.id_of("a0")], "the active tabs were not selected again after the move");
    }

    /// 레드팀 지적(높음): 되돌리기 전에 사용자가 둘째 창의 기준이던 탭(b0)을 시작 창으로 끌어 갔다. 예전에는 기준 탭이 지금 든 창으로 둘째 창의 탭을 모두 옮겨
    /// 둘째 창이 닫혔다. 이제 옮겨 갈 곳은 계획할 때의 제 창이고, 사용자가 옮긴 b0은 사용자가 둔 자리에 남는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tabs_are_never_moved_into_the_window_the_user_dragged_a_restored_tab_to() {
        let run = restore_two_windows(&["a0", "b0"], Some("b0")).await;
        assert!(run.sim.lock().unwrap().dragged, "the drag was simulated");
        assert_eq!(run.window_in_browser("b0"), Some(1), "b0 stays where the user dragged it");
        for u in ["b1", "b2", "b3", "b4"] {
            assert_eq!(run.window_in_browser(u), Some(2), "{u} belongs to the second window");
        }
        let moves: Vec<Value> = run.moves().into_iter().map(|(_, m)| m).collect();
        let ids = |us: &[&str]| us.iter().map(|u| run.id_of(u)).collect::<Vec<_>>();
        assert_eq!(moves, vec![json!({ "window": 2, "anchors": ids(&["b1", "b4"]), "targets": ids(&["b1", "b2", "b3", "b4"]) })]);
    }
}

/// 복원이 탭을 지난 실행의 스크롤 자리로 여는가. 가짜 브라우저가 `Target.createTarget`마다 페이지 N1, N2 …를 그 주소로 만든다(`extra`가 먼저 답하지 않으면).
#[cfg(test)]
mod scroll_tests {
    use super::{SavedSession, SavedTab, SavedWindow};
    use crate::controller::Controller;
    use crate::fakebrowser::{FakeBrowser, Reply, Req};
    use crate::page_server::{FETCH_BASE, FetchServer};
    use crate::settings::Settings;
    use crate::store::{Fidelity, Layers, Meta, PageText, Pane, Tile};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    type Extra = Arc<Mutex<Option<Box<dyn Fn(&Req) -> Option<Reply> + Send + Sync>>>>;

    async fn until(f: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        f()
    }

    async fn start(extra: Extra) -> (Controller, FakeBrowser) {
        start_with_vault(extra, crate::vault::Vault::default()).await
    }

    async fn start_with_vault(extra: Extra, vault: crate::vault::Vault) -> (Controller, FakeBrowser) {
        let data = std::env::temp_dir().join(format!("trcore-scroll-{}-{}", std::process::id(), crate::util::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        start_in(extra, vault, data).await
    }

    async fn start_in(extra: Extra, vault: crate::vault::Vault, data: std::path::PathBuf) -> (Controller, FakeBrowser) {
        let (fb, link) = FakeBrowser::new();
        fb.add_page("S", "about:blank", "New Tab");
        let (f, n) = (fb.clone(), Arc::new(Mutex::new(0)));
        fb.set_hook(move |r| {
            if let Some(reply) = extra.lock().unwrap().as_ref().and_then(|h| h(r)) {
                return Some(reply);
            }
            if r.method != "Target.createTarget" {
                return None;
            }
            let id = {
                let mut n = n.lock().unwrap();
                *n += 1;
                format!("N{n}")
            };
            f.created(&id, r.params["url"].as_str().unwrap_or(""), "t");
            Some(Reply::Ok(json!({ "targetId": id })))
        });
        let s = Settings { data_dir: data, auto: false, tick_ms: 600_000, grace_ms: 3_600_000, restore_session: true, vault, ..Settings::default() };
        let ctl = Controller::start(link, s, FETCH_BASE, |site| Arc::new(FetchServer::new(site))).await.expect("start");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "S" && t.attached)).await);
        (ctl, fb)
    }

    fn save_copy(ctl: &Controller, id: &str, url: &str, at: (i64, i64), fid: Fidelity) {
        save_copy_to(&ctl.0.store, id, url, at, fid, false);
    }

    fn save_copy_to(store: &crate::store::Store, id: &str, url: &str, at: (i64, i64), fid: Fidelity, post: bool) {
        let meta = Meta {
            id: id.into(), target_id: "old".into(), url: url.into(), title: "t".into(), favicon: String::new(), ts: 1, scroll_x: at.0, scroll_y: at.1,
            vw: 1000, vh: 800, dpr: 1.0, page_w: 1000, page_h: 3000, full_h: 3000, tiles: vec![Tile { y: 0, h: 3000, ok: true }], overlay: None, bytes: 10,
            fid, no_store: false, post, retired: None, hybrid: None, zoom: None,
        };
        store.save(meta, &Layers::default(), &PageText::default(), &[]).unwrap();
    }

    fn window(tabs: Vec<SavedTab>) -> SavedSession {
        SavedSession { windows: vec![SavedWindow { tabs, ..Default::default() }] }
    }

    /// 이 세션에서 부른 페이지 스크립트(`js::…`를 인자와 함께 부른 식) 중 `f`로 시작하는 것.
    fn calls_of(fb: &FakeBrowser, session: &str, f: &str) -> Vec<String> {
        let head = format!("({f})(");
        fb.calls("Runtime.evaluate").iter().filter(|r| r.session.as_deref() == Some(session)).filter_map(|r| r.params["expression"].as_str().filter(|e| e.starts_with(&head)).map(String::from)).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_readings_outside_the_saved_pixels_use_the_captured_viewport() {
        let (ctl, _) = start(Extra::default()).await;
        let url = "https://receipt.example/";
        save_copy(&ctl, "receipt", url, (0, 800), Fidelity::default());
        let mut m = ctl.0.store.meta("receipt").unwrap();
        m.post = true;
        m.overlay = Some(crate::store::Overlay { w: 1000, h: 800 });
        let t = SavedTab { post: true, scroll: Some((0, 1600)), ..Default::default() };
        assert_eq!(super::frozen_reading(&t, Some(&m)), t.scroll);
        m.tiles = vec![Tile { y: 800, h: 800, ok: true }];
        assert_eq!(super::frozen_reading(&t, Some(&m)), None);
        m.tiles = vec![Tile { y: 0, h: 3000, ok: false }];
        assert_eq!(super::frozen_reading(&t, Some(&m)).unwrap_or((m.scroll_x, m.scroll_y)), (0, 800));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_inner_only_reading_survives_serialization_without_changing_the_capture() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let orig = "https://panes.example/";
        let pane = Pane { sel: "#side".into(), y: 150, ..Default::default() };
        save_copy(&ctl, "pane-copy", orig, (0, 0), Fidelity { panes: vec![pane], ..Default::default() });
        let url = crate::frozen_url::build(ctl.0.base(), "pane-copy", orig);
        fb.created("R", &url, "reading");
        assert!(until(|| ctl.session_of("R").is_ok() && ctl.0.st.lock().unwrap().frozen.contains_key("R")).await);
        {
            let mut st = ctl.0.st.lock().unwrap();
            st.tabs.get_mut("R").unwrap().visible = true;
            st.frozen.get_mut("R").unwrap().home = Some(crate::controller::Home { x: 0, y: 0, vw: 1000, vh: 800 });
        }
        *extra.lock().unwrap() = Some(Box::new(|r| {
            let expr = r.params["expression"].as_str()?;
            expr.contains("(rows, put)").then(|| Reply::Ok(json!({ "result": { "type": "object", "value": [["#side", 0, 720]] } })))
        }));
        ctl.0.reading_tick().await;
        let saved = ctl.0.capture_tabs(&["R".into()]).pop().unwrap();
        let back: SavedTab = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        let meta = ctl.0.store.meta("pane-copy").unwrap();
        let (x, y, fid) = super::live_target(&back, Some(&meta)).unwrap();
        assert_eq!((x, y, fid.panes[0].y, meta.fid.panes[0].y), (0, 0, 720, 150));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn changing_the_timer_in_the_queue_or_pinning_before_send_cancels_sleep() {
        use crate::{freeze::FreezeOutcome, policy::Skip};
        let (ctl, fb) = start(Extra::default()).await;
        fb.created("A", "https://page.example/", "page");
        assert!(until(|| ctl.session_of("A").is_ok()).await);
        let inner = &ctl.0;
        let slots = inner.freeze_slots.acquire_many(crate::controller::FREEZE_SLOTS as u32).await.unwrap();
        let mut s = ctl.settings();
        s.detect_live_apps = false;
        s.freeze_after_ms = 60000;
        ctl.set_settings(s.clone());
        let at = inner.st.lock().unwrap().tabs.get("A").unwrap().last_active;
        let run = tokio::spawn(inner.clone().freeze_planned("A".into(), crate::freeze::Job { deep: false, picked: Some(at) }));
        assert!(until(|| inner.st.lock().unwrap().picked.contains_key("A")).await);
        s.freeze_after_ms = 0;
        ctl.set_settings(s);
        drop(slots);
        assert!(matches!(run.await.unwrap(), Some(FreezeOutcome::Skipped(Skip::Working))));
        {
            let mut st = inner.st.lock().unwrap();
            st.tabs.get_mut("A").unwrap().pinned = true;
            st.capture_signal = true;
        }
        let target = crate::frozen_url::build(inner.base(), "copy", "https://page.example/");
        let r = inner.replace_with("A", &ctl.session_of("A").unwrap(), "https://page.example/", &target, 0, inner.media_asks("A"), false, false).await;
        assert!(matches!(r, Err(Ok(FreezeOutcome::Skipped(Skip::Pinned)))), "{r:?}");
        assert!(!fb.calls("Runtime.evaluate").iter().any(|r| crate::js::script_name(r.params["expression"].as_str().unwrap_or("")) == "freeze-replace"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn long_post_snapshot_saves_both_halves_or_keeps_the_original() {
        use base64::Engine;
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let url = "https://result.example/";
        fb.created("P", url, "result");
        assert!(until(|| ctl.session_of("P").is_ok()).await);
        let mut s = ctl.settings();
        (s.auto, s.tile_h, s.max_page_h) = (true, 2000, 20_000);
        ctl.set_settings(s);
        {
            let mut st = ctl.0.st.lock().unwrap();
            st.tabs.get_mut("P").unwrap().visible = false;
            st.cur_loader.insert("P".into(), "post".into());
            st.docs.insert("P".into(), vec![("post".into(), crate::doc::DocInfo { post: true, no_store: Some(true), status: Some(200) })]);
            st.nav_at.insert("P".into(), 0);
        }
        for (missing, moved) in [(true, false), (false, true), (false, false)] {
            let browser = fb.clone();
            fb.set_metrics("P", json!({ "href": url, "x": 0, "y": 0, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete" }));
            *extra.lock().unwrap() = Some(Box::new(move |r| match r.method.as_str() {
                "Page.getLayoutMetrics" => Some(Reply::Ok(json!({ "cssContentSize": { "width": 1000, "height": 32000 } }))),
                "Page.getFrameTree" => Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": "P", "loaderId": "post", "url": url } } }))),
                "Runtime.evaluate" if r.params["expression"].as_str().unwrap_or("").contains("data-tr-pin-") => Some(Reply::Ok(json!({ "result": { "type": "object", "value": [] } }))),
                "Page.captureScreenshot" => {
                    let y = r.params["clip"]["y"].as_f64().unwrap_or_default() as u32;
                    if missing && y == 16000 { return Some(Reply::Err("tile unavailable".into())); }
                    if moved && r.params["format"] == "jpeg" {
                        browser.set_metrics("P", json!({ "href": url, "x": 0, "y": 75, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete" }));
                    }
                    Some(Reply::Ok(json!({ "data": base64::engine::general_purpose::STANDARD.encode(y.to_be_bytes()) })))
                }
                _ => None,
            }));
            ctl.0.post_copy_tick().await;
            let saved = ctl.0.snapshot().windows.into_iter().flat_map(|w| w.tabs).find(|t| t.url == url).unwrap();
            assert!(saved.post && !ctl.0.st.lock().unwrap().frozen.contains_key("P"));
            if missing || moved {
                assert!(saved.copy.is_none());
                continue;
            }
            let copy = saved.copy.unwrap();
            let meta = ctl.0.store.meta(&copy).unwrap();
            assert_eq!((meta.page_h, meta.tiles.len()), (32000, 16));
            for i in [8u32, 15] {
                assert_eq!(ctl.0.store.file(&copy, &format!("t{i}")).unwrap(), (i * 2000).to_be_bytes());
            }
        }
        assert!(fb.calls("Page.navigate").is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backup_failure_blocks_replacement_until_the_original_is_safe() {
        let (ctl, _) = start(Extra::default()).await;
        let inner = &ctl.0;
        let path = inner.session_path();
        let prev = inner.prev_session_path();
        let old = window(vec![SavedTab { url: "https://old.example/".into(), copy: Some("old-copy".into()), ..Default::default() }]);
        let vault = inner.store.vault();
        assert!(vault.write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        std::fs::create_dir(&prev).unwrap();
        *inner.startup.lock().unwrap() = super::Startup::NewTab;
        inner.restore_session().await;
        inner.finish_session();
        assert_eq!(super::load(vault, &path), Some(old.clone()));
        assert!(inner.pending.lock().unwrap().contains("old-copy"));
        assert!(inner.session.write_failed() && !inner.retry_final_session());
        std::fs::remove_dir(&prev).unwrap();
        assert!(!ctl.previous_offer());
        assert!(inner.retry_final_session());
        assert!(ctl.previous_offer());
        assert_eq!(super::load(vault, &prev), Some(old.clone()));
        assert_ne!(super::load(vault, &path), Some(old));
    }

    #[tokio::test]
    async fn failed_history_navigation_does_not_save_the_preceding_placeholder_as_current() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let (a, b) = ("https://a.example/", "https://b.example/");
        let history = [a, b].map(|url| super::SavedNav { url: url.into(), ..Default::default() });
        let old = window(vec![SavedTab { url: b.into(), active: true, history: history.into(), index: 1, ..Default::default() }]);
        let (vault, path) = (ctl.0.store.vault(), ctl.0.session_path());
        assert!(vault.write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        let browser = fb.clone();
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            let id = browser.target_of(r.session.as_deref()?)?;
            match r.method.as_str() {
                "Page.navigate" if r.params["url"] == b => Some(Reply::Err("Not attached to an active page".into())),
                "Page.navigate" => {
                    browser.changed(&id, r.params["url"].as_str()?, "A");
                    Some(Reply::Ok(json!({ "frameId": id })))
                }
                "Page.getNavigationHistory" => Some(Reply::Ok(json!({ "currentIndex": 0, "entries": [{ "id": 1, "url": browser.page_url(&id)? }] }))),
                _ => None,
            }
        }));
        ctl.restore_session().await;
        assert!(fb.calls("Page.navigate").iter().any(|r| r.params["url"] == b));
        assert!(crate::frozen_url::parse(ctl.0.base(), &fb.page_url("N1").unwrap()).is_some_and(|p| p.lazy && p.orig.as_deref() == Some(a)));
        ctl.0.refresh_history().await;
        ctl.0.save_session();
        let saved = super::load(vault, &path).unwrap();
        let tabs: Vec<_> = saved.windows.iter().flat_map(|w| &w.tabs).collect();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].url, b);
        assert_eq!((&tabs[0].history, tabs[0].index), (&old.windows[0].tabs[0].history, 1));

        let chosen = "https://c.example/";
        fb.changed("N1", chosen, "C");
        assert!(until(|| ctl.0.st.lock().unwrap().tabs.get("N1").is_some_and(|t| t.url == chosen)).await);
        ctl.0.save_session();
        let moved = super::load(vault, &path).unwrap();
        assert_eq!(moved.windows.iter().flat_map(|w| &w.tabs).map(|t| t.url.as_str()).collect::<Vec<_>>(), [chosen]);
        assert!(ctl.0.st.lock().unwrap().interrupted_history.is_empty());
    }

    #[tokio::test]
    async fn an_interrupted_workspace_tab_keeps_its_current_and_forward_entries() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        ctl.keep_out_of_session("S");
        let (a, b, c) = ("https://prior.example/", "https://current.example/", "https://forward.example/");
        let history = [a, b, c].map(|url| super::SavedNav { url: url.into(), ..Default::default() });
        let saved = SavedTab { url: b.into(), keep: true, history: history.into(), index: 1, ..Default::default() };
        let browser = fb.clone();
        *extra.lock().unwrap() = Some(Box::new(move |r| match r.method.as_str() {
            "Page.navigate" if r.params["url"] == b => Some(Reply::Err("Not attached to an active page".into())),
            "Page.navigate" => {
                browser.changed("S", r.params["url"].as_str()?, "A");
                Some(Reply::Ok(json!({ "frameId": "S" })))
            }
            "Page.getNavigationHistory" => Some(Reply::Ok(json!({ "currentIndex": 0, "entries": [{ "id": 1, "url": browser.page_url("S")? }] }))),
            _ => None,
        }));
        let built = ctl.restore_tab("S", &saved).await;
        assert!(fb.calls("Page.navigate").iter().any(|r| r.params["url"] == b));
        assert!(crate::frozen_url::parse(ctl.0.base(), &fb.page_url("S").unwrap()).is_some_and(|p| p.orig.as_deref() == Some(a)));
        ctl.0.refresh_history().await;
        let mut tabs = ctl.capture_tabs(&["S".into()]);
        if built == 0 { tabs.push(saved.clone()); } // The workspace also saves unopened tabs.
        assert_eq!(tabs.iter().map(|t| t.url.as_str()).collect::<Vec<_>>(), [b]);
        assert_eq!((&tabs[0].history, tabs[0].index), (&saved.history, 1));
        assert!(tabs[0].keep);
        fb.changed("S", c, "C");
        assert!(until(|| ctl.capture_tabs(&["S".into()]).first().is_some_and(|t| t.url == c)).await);
        assert!(ctl.0.st.lock().unwrap().interrupted_history.is_empty());
    }

    #[tokio::test]
    async fn interrupted_history_respects_wipe_and_retries_the_same_target() {
        for wipe in [true, false] {
            let extra = Extra::default();
            let (ctl, fb) = start(extra.clone()).await;
            let inner = &ctl.0;
            let (a, b, c) = ("https://prior.example/", "https://intended.example/", "https://forward.example/");
            let history = [a, b, c].map(|url| super::SavedNav { url: url.into(), ..Default::default() });
            inner.keep_previous(&window(vec![SavedTab { url: b.into(), active: true, history: history.into(), index: 1, ..Default::default() }]));
            inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            let browser = fb.clone();
            let blocked = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let reject = blocked.clone();
            let visits = Arc::new(Mutex::new(Vec::<String>::new()));
            let log = visits.clone();
            *extra.lock().unwrap() = Some(Box::new(move |r| {
                let id = browser.target_of(r.session.as_deref()?)?;
                let mut pages = log.lock().unwrap();
                match r.method.as_str() {
                    "Page.navigate" if r.params["url"] == b && reject.load(std::sync::atomic::Ordering::SeqCst) => Some(Reply::Err("Not attached to an active page".into())),
                    "Page.navigate" => {
                        let url = r.params["url"].as_str()?;
                        pages.push(url.to_owned());
                        browser.changed(&id, url, "page");
                        Some(Reply::Ok(json!({ "frameId": id })))
                    }
                    "Page.navigateToHistoryEntry" => {
                        browser.changed(&id, pages.get(r.params["entryId"].as_u64()? as usize)?, "page");
                        Some(Reply::Ok(json!({})))
                    }
                    "Page.getNavigationHistory" => {
                        let url = browser.page_url(&id)?;
                        let current = pages.iter().position(|u| u == &url)?;
                        let entries: Vec<_> = pages.iter().enumerate().map(|(i, u)| json!({"id": i, "url": u})).collect();
                        Some(Reply::Ok(json!({ "currentIndex": current, "entries": entries })))
                    }
                    _ => None,
                }
            }));
            let path = inner.session_path();
            if wipe {
                inner.rebuild_hold_ms.store(250, std::sync::atomic::Ordering::SeqCst);
                let clearing = async {
                    assert!(until(|| fb.calls("Page.navigate").iter().any(|r| r.params["url"] == b)).await);
                    ctl.wipe_all().await;
                };
                tokio::join!(ctl.restore_previous_session(), clearing);
                inner.save_session();
                assert!(!inner.prev_session_path().exists());
                let saved = super::load(inner.store.vault(), &path).unwrap_or_default();
                assert!(saved.windows.iter().flat_map(|w| &w.tabs).all(|t| t.url != b && t.history.iter().all(|n| n.url != b)));
            } else {
                std::fs::create_dir(&path).unwrap();
                ctl.restore_previous_session().await;
                std::fs::remove_dir(&path).unwrap();
                ctl.restore_previous_session().await;
                assert!(inner.prev_session_path().exists(), "a repeated navigation failure still allows another retry");
                blocked.store(false, std::sync::atomic::Ordering::SeqCst);
                ctl.restore_previous_session().await;
                assert_eq!(fb.page_url("N1").as_deref(), Some(b));
                let pages = visits.lock().unwrap();
                assert_eq!(pages.len(), 3, "the forward entry must survive retry");
                assert_eq!(crate::frozen_url::parse(inner.base(), &pages[2]).unwrap().orig.as_deref(), Some(c));
                assert_eq!(fb.calls("Target.createTarget").len(), 1);
                assert!(!inner.prev_session_path().exists());
            }
            assert!(inner.st.lock().unwrap().interrupted_history.is_empty());
        }
    }

    #[tokio::test]
    async fn a_same_url_tab_cannot_replace_another_receipt_during_partial_recovery() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let inner = &ctl.0;
        let url = "https://receipt.example/";
        for id in ["paid1", "paid2"] {
            save_copy_to(&inner.store, id, url, (0, 0), Fidelity::default(), true);
        }
        fb.created("live", url, "unrelated");
        fb.created("other", &crate::frozen_url::build_post(inner.base(), "paid2", url, "second"), "second");
        assert!(until(|| inner.st.lock().unwrap().frozen.contains_key("other")).await);
        let receipt = |id: &str| SavedTab { url: url.into(), post: true, copy: Some(id.into()), ..Default::default() };
        let old = window(vec![receipt("paid1"), receipt("paid2"), receipt("missing"), SavedTab { url: "https://failed.example/".into(), keep: true, ..Default::default() }]);
        inner.keep_previous(&old);
        inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
        let path = inner.session_path();
        std::fs::create_dir(&path).unwrap();
        let browser = fb.clone();
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            if r.method == "Page.navigate" {
                let id = browser.target_of(r.session.as_deref()?)?;
                browser.changed(&id, r.params["url"].as_str()?, "first");
            }
            (r.method == "Target.createTarget" && r.params["url"] == "https://failed.example/").then(|| Reply::Err("blocked".into()))
        }));
        assert_eq!(ctl.restore_previous_session().await, 2);
        assert_eq!(super::load(inner.store.vault(), &inner.prev_session_path()), Some(old));
        std::fs::remove_dir(&path).unwrap();
        inner.save_session();
        assert_eq!(ctl.restore_previous_session().await, 0);
        assert!(!inner.prev_session_path().exists());
        let saved = super::load(inner.store.vault(), &path).unwrap();
        assert_eq!(saved.copies(), ["paid1".into(), "paid2".into()].into());
        let tabs: Vec<_> = saved.windows.iter().flat_map(|w| &w.tabs).collect();
        assert_eq!(tabs.iter().filter(|t| t.url == url && t.post && t.copy.is_none()).count(), 1);
        assert_eq!(tabs.iter().filter(|t| t.url == "https://failed.example/").count(), 1);
        let nav = fb.calls("Page.navigate");
        assert_eq!(nav.len(), 2);
        assert!(nav.iter().all(|r| crate::frozen_url::parse(inner.base(), r.params["url"].as_str().unwrap()).is_some_and(|p| p.post && (p.lazy || p.id == "paid1"))));
        assert!(!fb.calls("Target.createTarget").iter().any(|r| r.params["url"] == url));
    }

    #[tokio::test]
    async fn partial_recovery_survives_the_next_save_and_startup_backup_once() {
        for startup in [super::Startup::NewTab, super::Startup::Urls(vec!["https://chosen.example/".into()])] {
            let extra = Extra::default();
            let (ctl, _) = start(extra.clone()).await;
            let inner = &ctl.0;
            let (a, b) = ("https://a.example/", "https://b.example/");
            let old = window([a, b].map(|url| SavedTab { url: url.into(), keep: true, ..Default::default() }).into());
            inner.keep_previous(&old);
            inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            *extra.lock().unwrap() = Some(Box::new(move |r| (r.method == "Target.createTarget" && r.params["url"] == b).then(|| Reply::Err("blocked".into()))));
            let path = inner.session_path();
            let vault = inner.store.vault().clone();
            std::fs::create_dir(&path).unwrap();
            assert_eq!(ctl.restore_previous_session().await, 1);
            assert_eq!(super::load(&vault, &inner.prev_session_path()), Some(old));
            std::fs::remove_dir(&path).unwrap();
            inner.save_session();
            let saved = super::load(&vault, &path).unwrap();
            assert_eq!(saved.windows.iter().flat_map(|w| w.tabs.iter().map(|t| t.url.as_str())).collect::<Vec<_>>(), [a, b]);
            inner.finish_session();
            let data = ctl.settings().data_dir;
            drop(ctl);
            let (next, _) = start_in(Extra::default(), vault.clone(), data).await;
            next.set_startup(startup);
            next.restore_session().await;
            assert_eq!(super::load(&vault, &next.0.prev_session_path()), Some(saved));
            assert_eq!(next.restore_previous_session().await, 2);
            assert_eq!(next.restore_previous_session().await, 0);
            let restored = super::load(&vault, &path).unwrap();
            for url in [a, b] {
                assert_eq!(restored.windows.iter().flat_map(|w| &w.tabs).filter(|t| t.url == url).count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn an_interrupted_archive_reopen_never_records_a_synced_deletion() {
        let extra = Extra::default();
        let (ctl, _) = start(extra.clone()).await;
        let inner = &ctl.0;
        inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
        let entry = crate::archive::Entry { id: "row".into(), url: "https://archive.example/".into(), title: String::new(), favicon: String::new(), archived_at: 1,
            post: false, copy: None, history: Vec::new(), index: 0 };
        {
            let mut archive = inner.archive.lock().unwrap();
            archive.set_sync_enabled(true);
            archive.add(entry.clone()).unwrap();
        }
        let weak = Arc::downgrade(inner);
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            if r.method == "Target.createTarget" {
                weak.upgrade().unwrap().finish_session();
            }
            None
        }));
        assert!(ctl.archive_restore("row").await.is_err());
        assert_eq!(ctl.archive_search(""), [entry]);
        assert!(inner.archive.lock().unwrap().user_deleted().is_empty());
        ctl.cancel_shutdown();
        *extra.lock().unwrap() = None;
        ctl.archive_restore("row").await.unwrap();
        assert!(inner.archive.lock().unwrap().user_deleted().contains("row"));
        assert!(super::load(inner.store.vault(), &inner.session_path()).unwrap().windows.iter().flat_map(|w| &w.tabs).any(|t| t.url == "https://archive.example/"));
    }

    #[tokio::test]
    async fn retry_after_a_failed_session_write_reuses_the_redirected_target() {
        let (original, dest) = ("http://site.example/", "https://site.example/");
        for keep in [true, false] {
            let extra = Extra::default();
            let (ctl, fb) = start(extra.clone()).await;
            let inner = &ctl.0;
            inner.keep_previous(&window(vec![SavedTab { url: original.into(), keep, ..Default::default() }]));
            inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            let browser = fb.clone();
            *extra.lock().unwrap() = Some(Box::new(move |r| match r.method.as_str() {
                "Target.createTarget" if keep => {
                    browser.created("redirected", dest, "redirect");
                    Some(Reply::Ok(json!({"targetId": "redirected"})))
                }
                "Page.navigate" if !keep => {
                    browser.changed("N1", r.params["url"].as_str()?, "placeholder");
                    Some(Reply::Ok(json!({"frameId": "N1"})))
                }
                "Page.getNavigationHistory" => Some(Reply::Ok(json!({"currentIndex": 0, "entries": [{"url": dest, "userTypedURL": original}]}))),
                _ => None,
            }));
            let path = inner.session_path();
            std::fs::create_dir(&path).unwrap();
            assert_eq!(ctl.restore_previous_session().await, 1);
            if !keep {
                assert!(crate::frozen_url::parse(inner.base(), &fb.page_url("N1").unwrap()).is_some_and(|p| p.lazy));
                fb.changed("N1", dest, "redirect");
                assert!(until(|| inner.st.lock().unwrap().tabs.get("N1").is_some_and(|t| t.url == dest)).await);
            }
            std::fs::remove_dir(&path).unwrap();
            assert_eq!(ctl.restore_previous_session().await, 0);
            let saved = super::load(inner.store.vault(), &path).unwrap();
            assert_eq!(saved.windows.iter().flat_map(|w| &w.tabs).filter(|t| t.url == dest).count(), 1);
            assert!(!inner.prev_session_path().exists());
        }
    }

    #[tokio::test]
    async fn archive_redirect_requires_the_created_targets_current_navigation() {
        let (original, dest) = ("http://archive.example/story", "https://www.archive.example/story/");
        for verified in [false, true] {
            let extra = Extra::default();
            let (ctl, fb) = start(extra.clone()).await;
            let inner = &ctl.0;
            inner.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            let entry = crate::archive::Entry { id: "row".into(), url: original.into(), title: String::new(), favicon: String::new(), archived_at: 1,
                post: false, copy: None, history: Vec::new(), index: 0 };
            {
                let mut archive = inner.archive.lock().unwrap();
                archive.set_sync_enabled(true);
                archive.add(entry.clone()).unwrap();
            }
            fb.created("sibling", original, "unrelated");
            *extra.lock().unwrap() = Some(Box::new(move |r| match r.method.as_str() {
                "Target.createTarget" => {
                    fb.created("created", dest, "redirect");
                    Some(Reply::Ok(json!({"targetId": "created"})))
                }
                "Page.getNavigationHistory" => {
                    let typed = if verified || fb.target_of(r.session.as_deref()?)? != "created" { original } else { dest };
                    Some(Reply::Ok(json!({"currentIndex": 1, "entries": [
                        {"url": dest, "userTypedURL": original}, {"url": dest, "userTypedURL": typed}
                    ]})))
                }
                _ => None,
            }));
            assert_eq!(ctl.archive_restore("row").await.is_ok(), verified);
            assert_eq!(inner.archive.lock().unwrap().user_deleted().contains("row"), verified);
            if verified {
                let saved = super::load(inner.store.vault(), &inner.session_path()).unwrap();
                assert!(saved.windows.iter().flat_map(|w| &w.tabs).any(|t| t.url == dest));
            } else {
                assert_eq!(ctl.archive_search(""), [entry]);
            }
        }
    }

    #[tokio::test]
    async fn startup_cleanup_spares_a_tab_used_during_target_creation() {
        for chosen in [true, false] {
            let extra = Extra::default();
            let (ctl, fb) = start(extra.clone()).await;
            let browser = fb.clone();
            *extra.lock().unwrap() = Some(Box::new(move |r| {
                if r.method == "Target.createTarget" {
                    browser.changed("S", "https://work.example/", "draft");
                }
                (r.method == "Page.getNavigationHistory").then(|| Reply::Ok(json!({"currentIndex": 0, "entries": [{"url": "https://work.example/"}]})))
            }));
            let url = "https://chosen.example/".to_owned();
            if chosen {
                ctl.0.open_startup_urls(&[url]).await;
            } else {
                ctl.0.restore_saved(&window(vec![SavedTab { url, active: true, ..Default::default() }])).await;
            }
            assert_eq!(fb.calls("Target.createTarget").len(), 1);
            assert!(fb.calls("Target.closeTarget").is_empty() && fb.calls("Page.close").is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn manual_retries_do_not_carry_duplicates_or_delete_a_replacement() {
        let extra = Extra::default();
        let (ctl, _) = start(extra.clone()).await;
        let inner = &ctl.0;
        let a = SavedTab { url: "https://a.example/".into(), keep: true, ..Default::default() };
        let first = window(vec![a.clone(), a]);
        inner.keep_previous(&first);
        *extra.lock().unwrap() = Some(Box::new(|r| (r.method == "Target.createTarget").then(|| Reply::Err("unavailable".into()))));
        for _ in 0..2 {
            assert_eq!(ctl.restore_previous_session().await, 0);
            assert!(inner.carried.lock().unwrap().is_empty());
            assert!(ctl.previous_offer());
        }
        let replacement = window(vec![SavedTab { url: "https://b.example/".into(), ..Default::default() }]);
        let (weak, next) = (Arc::downgrade(inner), replacement.clone());
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            if r.method == "Target.createTarget" {
                weak.upgrade().unwrap().keep_previous(&next);
            }
            None
        }));
        assert_eq!(ctl.restore_previous_session().await, 2);
        assert_eq!(super::load(inner.store.vault(), &inner.prev_session_path()), Some(replacement));
        assert!(ctl.previous_offer());
        assert_eq!(inner.snapshot().windows.iter().map(|w| w.tabs.len()).sum::<usize>(), 2);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn restart_after_failed_wipe_skips_old_files_but_restores_replacements() {
        use crate::vault::{KEY_LEN, Vault};
        use std::os::unix::fs::PermissionsExt;
        for replace in [false, true] {
            let (ctl, _) = start_with_vault(Extra::default(), Vault::memory_only()).await;
            let dir = ctl.settings().data_dir;
            let disk = Vault::with_key(&[6; KEY_LEN]);
            let path = ctl.0.session_path();
            let prev = ctl.0.prev_session_path();
            let seed = |file: &std::path::Path, url: &str| {
                let saved = window(vec![SavedTab { url: url.into(), active: true, ..Default::default() }]);
                assert!(disk.write(file, super::LABEL, &serde_json::to_vec(&saved).unwrap()).unwrap());
            };
            seed(&path, "https://old.example/");
            seed(&prev, "https://previous.example/");
            ctl.restore_session().await;
            let permissions = std::fs::metadata(&dir).unwrap().permissions();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            let report = ctl.wipe_all().await;
            ctl.stop();
            drop(ctl);
            std::fs::set_permissions(&dir, permissions).unwrap();
            assert!(report.incomplete && path.is_file() && prev.is_file());
            if replace { seed(&path, "https://new.example/"); }
            let (next, fb) = start_in(Extra::default(), disk.clone(), dir.clone()).await;
            next.restore_session().await;
            let offered = next.has_previous_session() || next.previous_session().is_some();
            let manual = next.restore_previous_session().await;
            let opened: Vec<_> = fb.calls("Target.createTarget").iter().map(|r| r.params["url"].clone()).collect();
            next.stop();
            let _ = std::fs::remove_dir_all(dir);
            assert_eq!((offered, manual, opened), (false, 0, if replace { vec![json!("https://new.example/")] } else { vec![] }));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unlock_on_either_side_of_startup_keeps_the_original_session_once() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        for early in [true, false] {
            let vault = Vault::memory_only();
            let (ctl, fb) = start_with_vault(Extra::default(), vault.clone()).await;
            let inner = &ctl.0;
            let saved = window(vec![SavedTab { url: "https://old.example/".into(), active: true, ..Default::default() }]);
            let provider = FixedKey([6; KEY_LEN]);
            assert!(Vault::open(&provider).write(&inner.session_path(), super::LABEL, &serde_json::to_vec(&saved).unwrap()).unwrap());
            ctl.set_startup(super::Startup::NewTab);
            if !early { ctl.restore_session().await; }
            assert!(vault.retry_held(&provider));
            if early {
                assert!(!ctl.vault_unlocked().await);
                assert!(!ctl.has_previous_session());
                ctl.restore_session().await;
            } else {
                assert!(ctl.vault_unlocked().await);
            }
            assert!(ctl.previous_offer());
            assert_eq!(super::load(&vault, &inner.prev_session_path()), Some(saved));
            assert!(fb.calls("Target.createTarget").is_empty());
        }
    }

    #[tokio::test]
    async fn held_key_at_startup_defers_post_until_the_copy_index_is_loaded() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        let vault = Vault::memory_only();
        let (ctl, fb) = start_with_vault(Extra::default(), vault.clone()).await;
        let provider = FixedKey([6; KEY_LEN]);
        let disk = Vault::open(&provider);
        let id = crate::util::new_id();
        let url = "https://receipt.example/";
        let store = crate::store::Store::open(&ctl.settings().data_dir.join("copies"), disk.clone()).unwrap();
        save_copy_to(&store, &id, url, (0, 0), Fidelity::default(), true);
        drop(store);
        let old = window(vec![SavedTab { url: url.into(), post: true, active: true, copy: Some(id.clone()), ..Default::default() }]);
        let path = ctl.0.session_path();
        assert!(disk.write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        assert!(vault.retry_held(&provider));
        let entry = crate::archive::Entry { id: "row".into(), url: url.into(), title: String::new(), favicon: String::new(), archived_at: 1,
            post: true, copy: Some(id.clone()), history: Vec::new(), index: 0 };
        assert!(ctl.open_archived(&entry).await.is_err());
        ctl.restore_session().await;
        assert!(fb.calls("Target.createTarget").is_empty());
        assert_eq!(super::load(&vault, &path), Some(old));
        assert!(ctl.vault_unlocked().await);
        assert_eq!(fb.calls("Target.createTarget").len(), 1);
        let saved = super::load(&vault, &path).unwrap();
        let receipt = &saved.windows[0].tabs[0];
        assert!(receipt.post && receipt.copy.as_ref() == Some(&id));
        assert!(fb.calls("Page.navigate").iter().any(|r| r.params["url"].as_str().is_some_and(|u| u.contains(&id))));
        assert!(!fb.calls("Page.navigate").iter().any(|r| r.params["url"] == url));
    }

    #[tokio::test]
    async fn closed_unlock_retries_a_failed_backup_before_replacing_the_session() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        let vault = Vault::memory_only();
        let (ctl, fb) = start_with_vault(Extra::default(), vault.clone()).await;
        let old = window(vec![SavedTab { url: "https://old.example/".into(), ..Default::default() }]);
        let provider = FixedKey([6; KEY_LEN]);
        let (path, prev) = (ctl.0.session_path(), ctl.0.prev_session_path());
        assert!(Vault::open(&provider).write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        std::fs::create_dir(&prev).unwrap();
        ctl.set_startup(super::Startup::NewTab);
        ctl.restore_session().await;
        fb.created("L", "https://live.example/", "live");
        assert!(until(|| ctl.session_of("L").is_ok()).await);
        ctl.begin_quit();
        assert!(!ctl.session_write_failed());
        assert!(vault.retry_held(&provider));
        assert!(!ctl.vault_unlocked().await);
        assert!(ctl.session_write_failed() && !ctl.retry_session_write());
        assert_eq!(super::load(&vault, &path), Some(old.clone()));
        std::fs::remove_dir(&prev).unwrap();
        assert!(ctl.retry_session_write() && !ctl.session_write_failed());
        assert_eq!(super::load(&vault, &prev), Some(old));
        assert_eq!(super::load(&vault, &path).unwrap().windows[0].tabs[0].url, "https://live.example/");
    }

    #[tokio::test]
    async fn unlock_waits_for_the_locked_startup_read_to_publish_readiness() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        let vault = Vault::memory_only();
        let (ctl, _) = start_with_vault(Extra::default(), vault.clone()).await;
        let old = window(vec![SavedTab { url: "https://old.example/".into(), ..Default::default() }]);
        let provider = FixedKey([6; KEY_LEN]);
        let path = ctl.0.session_path();
        assert!(Vault::open(&provider).write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        ctl.set_startup(super::Startup::Urls(vec!["https://chosen.example/".into()]));
        let startup = ctl.restore_session();
        tokio::pin!(startup);
        // The file was unreadable and opening the chosen pages has yielded before readiness.
        assert!(futures_util::poll!(&mut startup).is_pending());
        assert!(vault.retry_held(&provider));
        let unlock = ctl.vault_unlocked();
        tokio::pin!(unlock);
        assert!(futures_util::poll!(&mut unlock).is_pending());
        assert!(vault.writes_held());
        startup.await;
        assert_eq!(super::load(&vault, &path), Some(old.clone()));
        assert!(!ctl.previous_offer());
        assert!(unlock.await);
        assert!(ctl.previous_offer());
        assert_eq!(super::load(&vault, &ctl.0.prev_session_path()), Some(old));
    }

    #[tokio::test]
    async fn quit_while_unlock_opens_a_tab_keeps_both_sessions() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        let vault = Vault::memory_only();
        let extra = Extra::default();
        let (ctl, fb) = start_with_vault(extra.clone(), vault.clone()).await;
        let old = window(vec![SavedTab { url: "https://old.example/".into(), active: true, ..Default::default() }]);
        let provider = FixedKey([6; KEY_LEN]);
        let path = ctl.0.session_path();
        assert!(Vault::open(&provider).write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        ctl.restore_session().await;
        fb.created("L", "https://live.example/", "live");
        assert!(until(|| ctl.session_of("L").is_ok()).await);
        let weak = Arc::downgrade(&ctl.0);
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            if r.method == "Target.createTarget" {
                let inner = weak.upgrade().unwrap();
                let v = inner.store.vault();
                // A writer that passed the readiness check before begin_merge arrives late.
                inner.session.save(v, &inner.session_path(), || Some("stale".into()));
                inner.finish_session();
                assert_eq!(super::load(v, &inner.session_path()), Some(old.clone()));
            }
            None
        }));
        assert!(vault.retry_held(&provider));
        assert!(ctl.vault_unlocked().await);
        assert!(ctl.is_shutting_down() && !ctl.previous_offer());
        let saved = super::load(&vault, &path).unwrap();
        let urls: Vec<_> = saved.windows.iter().flat_map(|w| w.tabs.iter().map(|t| t.url.as_str())).collect();
        assert_eq!(urls, ["https://live.example/", "https://old.example/"]);
    }

    #[tokio::test]
    async fn quit_during_unlock_retries_only_current_and_outstanding_duplicates() {
        use crate::vault::{KEY_LEN, Vault, tests::FixedKey};
        let vault = Vault::memory_only();
        let extra = Extra::default();
        let (ctl, fb) = start_with_vault(extra.clone(), vault.clone()).await;
        let url = "https://duplicate.example/";
        let old = window(["existing", "closed", "outstanding"].map(|title| SavedTab { url: url.into(), title: title.into(), keep: true, ..Default::default() }).into());
        let provider = FixedKey([6; KEY_LEN]);
        let path = ctl.0.session_path();
        assert!(Vault::open(&provider).write(&path, super::LABEL, &serde_json::to_vec(&old).unwrap()).unwrap());
        ctl.restore_session().await;
        fb.created("L", url, "live");
        assert!(until(|| ctl.session_of("L").is_ok()).await);
        let count = std::sync::atomic::AtomicUsize::new(0);
        *extra.lock().unwrap() = Some(Box::new(move |r| {
            (r.method == "Target.createTarget" && count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1).then_some(Reply::Pending)
        }));
        assert!(vault.retry_held(&provider));
        let unlock = tokio::spawn({ let ctl = ctl.clone(); async move { ctl.vault_unlocked().await } });
        assert!(until(|| fb.calls("Target.createTarget").len() == 2 && ctl.session_of("N1").is_ok()).await);
        fb.destroyed("N1");
        assert!(until(|| ctl.was_closed("N1")).await);
        ctl.begin_quit();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        fb.created("N2", url, "late");
        fb.complete(fb.calls("Target.createTarget")[1].id, Reply::Ok(json!({ "targetId": "N2" })));
        assert!(!unlock.await.unwrap() && ctl.session_write_failed());
        std::fs::remove_dir(&path).unwrap();
        assert!(ctl.retry_session_write());
        let saved = super::load(&vault, &path).unwrap();
        let titles: Vec<_> = saved.windows.iter().flat_map(|w| w.tabs.iter().map(|t| t.title.as_str())).collect();
        assert_eq!(titles, ["live", "outstanding"]);
        ctl.cancel_shutdown();
        ctl.begin_quit();
        let reopened = super::load(&vault, &path).unwrap();
        assert_eq!(reopened.windows.iter().flat_map(|w| &w.tabs).filter(|t| t.url == url).count(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_and_restored_targets_never_retry_in_another_context() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        *extra.lock().unwrap() = Some(Box::new(|r| (r.method == "Target.createTarget").then(|| Reply::Err("context gone".into()))));
        ctl.0.open_startup_urls(&["https://chosen.example/".into()]).await;
        ctl.0.restore_saved(&window(vec![SavedTab { url: "https://restore.example/".into(), active: true, ..Default::default() }])).await;
        let calls = fb.calls("Target.createTarget");
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|r| r.params["browserContextId"] == "DEFAULT"));
        assert_eq!(calls[0].params["url"], "https://chosen.example/");
        assert_eq!(calls[1].params["url"], "https://restore.example/");
    }

    /// 결함(S1): 복원은 진짜 페이지로 여는 탭의 자리를 활성 탭에만, 그것도 바깥 위치만 맞췄다. 바깥은 맨 위이고 안쪽 칸만 900까지 내려 읽던 앱을 복사본으로
    /// 둔 채 끝내면 다음 실행에 그 칸이 맨 위였고, 보이지 않는 재우지 않기 탭은 저장된 바깥 위치(600)마저 버려졌다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tabs_opened_live_at_startup_get_their_saved_outer_and_inner_positions() {
        let (ctl, fb) = start(Extra::default()).await;
        let pane = Pane { sel: "#side".into(), x: 0, y: 140, rect: [0.0, 0.0, 300.0, 600.0], room: [true, true, false, false], fp: "f00d".into(), fk: "k1".into(), size: [300.0, 600.0] };
        save_copy(&ctl, "cpA", "https://app.example/", (0, 0), Fidelity { panes: vec![pane], ..Default::default() });
        let a = SavedTab { url: "https://app.example/".into(), title: "a".into(), copy: Some("cpA".into()), active: true, scroll: Some((0, 0)), pane_scroll: vec![("#side".into(), 0, 900)], ..Default::default() };
        let b = SavedTab { url: "https://kept.example/".into(), title: "b".into(), keep: true, scroll: Some((0, 600)), ..Default::default() };
        ctl.0.restore_saved(&window(vec![a, b])).await;
        let id_of = |u: &str| ctl.list_tabs().into_iter().find(|t| t.url == u).map(|t| t.id).expect("opened live");
        let (sa, sb) = (ctl.session_of(&id_of("https://app.example/")).unwrap(), ctl.session_of(&id_of("https://kept.example/")).unwrap());
        // 위치 맞추기는 진짜 문서가 커밋된 뒤에 시작한다
        for (sess, url) in [(&sa, "https://app.example/"), (&sb, "https://kept.example/")] {
            let id = id_of(url);
            fb.emit(Some(sess), "Page.frameNavigated", json!({ "frame": { "id": id, "loaderId": "L1", "url": url }, "type": "Navigation" }));
        }
        assert!(
            until(|| calls_of(&fb, &sa, crate::js::RESTORE_FIDELITY).iter().any(|e| e.contains(r##""sel":"#side""##) && e.contains(r#""y":900"#))).await,
            "the selected copy's inner pane was not restored on the live page"
        );
        assert!(until(|| calls_of(&fb, &sb, crate::js::SCROLL_TO).iter().any(|e| e.ends_with("(0,600)"))).await, "the inactive kept-live tab was not scrolled to its saved position");
    }

    /// 결함(S3): 탭을 만드는 답과 창을 묻는 답을 기다린 뒤에야 자리를 맡겨, 그 사이 탭이 붙고 첫 문서가 커밋된 빠른 페이지는 맡긴 것을 아무도 시작하지 않았다.
    /// 여기서는 탭을 만드는 답을 붙들어 둔 채 탭이 붙고 문서가 커밋된다. 자리는 그 문서에 한 번만 맞춘다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_saved_position_reaches_a_page_that_committed_before_the_restore_heard_back() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let (f, held) = (fb.clone(), Arc::new(Mutex::new(None::<u64>)));
        let h = held.clone();
        *extra.lock().unwrap() = Some(Box::new(move |r: &Req| match r.method.as_str() {
            "Target.createTarget" => {
                f.created("N1", r.params["url"].as_str().unwrap_or(""), "t");
                *h.lock().unwrap() = Some(r.id);
                Some(Reply::Pending)
            }
            // 맞춘 뒤에는 그 자리에 있다고 답한다: 맞추기가 한 번이면 이 식도 한 번이다
            "Runtime.evaluate" if r.params["expression"].as_str().is_some_and(|e| e.starts_with(&format!("({})(", crate::js::SCROLL_TO))) => {
                f.set_metrics("N1", json!({ "href": "https://fast.example/", "x": 0, "y": 600, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false }));
                None
            }
            _ => None,
        }));
        let t = SavedTab { url: "https://fast.example/".into(), title: "f".into(), active: true, scroll: Some((0, 600)), ..Default::default() };
        let restoring = {
            let ctl = ctl.clone();
            tokio::spawn(async move { ctl.0.restore_saved(&window(vec![t])).await })
        };
        assert!(until(|| held.lock().unwrap().is_some() && ctl.list_tabs().iter().any(|t| t.id == "N1" && t.attached)).await, "N1 attached");
        let sess = ctl.session_of("N1").unwrap();
        fb.emit(Some(&sess), "Page.frameNavigated", json!({ "frame": { "id": "N1", "loaderId": "L1", "url": "https://fast.example/" }, "type": "Navigation" }));
        assert!(until(|| ctl.0.st.lock().unwrap().cur_loader.get("N1").is_some_and(|l| l == "L1")).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(calls_of(&fb, &sess, crate::js::SCROLL_TO).is_empty(), "nothing was scrolled before the restore knew the tab");
        fb.complete(held.lock().unwrap().unwrap(), Reply::Ok(json!({ "targetId": "N1" })));
        restoring.await.unwrap();
        assert!(until(|| !ctl.0.st.lock().unwrap().restore.contains_key("N1")).await, "the restore finished");
        assert_eq!(calls_of(&fb, &sess, crate::js::SCROLL_TO), [format!("({})(0,600)", crate::js::SCROLL_TO)], "the saved position is applied exactly once");
    }

    /// 결함(R1): 탭이 붙고 탭을 만든 답이 왔는데 진짜 페이지는 아직 커밋되지 않았으면(느린 연결: 빈 문서), 복원이 그 빈 문서에서 위치 맞추기를 시작했다.
    /// 빈 문서에서 시간을 다 쓰거나 진짜 페이지의 커밋을 다른 문서로 간 것으로 보고 그만두어 맡긴 자리가 사라졌고, 진짜 페이지는 맨 위로 열렸다.
    /// 여기서는 붙음 → 탭을 만든 답 → 빈 문서 커밋 → 잠시 뒤 진짜 페이지 커밋 순서로 온다. 자리는 진짜 페이지에 한 번만 맞춘다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_saved_position_waits_for_the_real_page_that_commits_after_the_restore_heard_back() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let f = fb.clone();
        *extra.lock().unwrap() = Some(Box::new(move |r: &Req| match r.method.as_str() {
            "Runtime.evaluate" if r.params["expression"].as_str().is_some_and(|e| e.starts_with(&format!("({})(", crate::js::SCROLL_TO))) => {
                f.set_metrics("N1", json!({ "href": "https://slow.example/", "x": 0, "y": 600, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false }));
                None
            }
            _ => None,
        }));
        let t = SavedTab { url: "https://slow.example/".into(), title: "s".into(), active: true, scroll: Some((0, 600)), ..Default::default() };
        let restoring = {
            let ctl = ctl.clone();
            tokio::spawn(async move { ctl.0.restore_saved(&window(vec![t])).await })
        };
        assert!(
            until(|| ctl.0.st.lock().unwrap().restore.contains_key("N1") && ctl.list_tabs().iter().any(|t| t.id == "N1" && t.attached)).await,
            "N1 attached and the restore registered its position"
        );
        let sess = ctl.session_of("N1").unwrap();
        fb.emit(Some(&sess), "Page.frameNavigated", json!({ "frame": { "id": "N1", "loaderId": "L0", "url": "about:blank" }, "type": "Navigation" }));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(calls_of(&fb, &sess, crate::js::SCROLL_TO).is_empty(), "nothing was scrolled on the blank document");
        assert!(ctl.0.st.lock().unwrap().restore.contains_key("N1"), "the saved position was kept for the real page");
        fb.emit(Some(&sess), "Page.frameNavigated", json!({ "frame": { "id": "N1", "loaderId": "L1", "url": "https://slow.example/" }, "type": "Navigation" }));
        restoring.await.unwrap();
        assert!(until(|| !ctl.0.st.lock().unwrap().restore.contains_key("N1")).await, "the restore finished");
        assert_eq!(calls_of(&fb, &sess, crate::js::SCROLL_TO), [format!("({})(0,600)", crate::js::SCROLL_TO)], "the saved position is applied exactly once, on the real page");
    }

    /// 결함(F3): `Page.enable` 전에 커밋한 빠른 페이지가 자리를 맡기기 전에 붙으면, 붙을 때는 맡긴 것이 없어 프레임 트리를 읽지 않았고 맡길 때는 지금 문서를 몰라
    /// 다음 커밋까지 아무것도 시작하지 않았다(그 페이지는 맨 위에 남았다). 여기서는 커밋 이벤트 없이 붙은 뒤에 탭을 만든 답이 온다(N1).
    /// 맡길 때 프레임 트리로 지금 문서를 알아 한 번 맞춘다. 그 트리를 읽는 사이 커밋이 와도(N2) 두 번 시작하지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fast_page_that_attached_before_its_position_was_registered_is_restored_once() {
        let extra = Extra::default();
        let (ctl, fb) = start(extra.clone()).await;
        let (f, n, armed, tree_held) = (fb.clone(), Arc::new(Mutex::new(0)), Arc::new(Mutex::new(false)), Arc::new(Mutex::new(None::<u64>)));
        let (a, th) = (armed.clone(), tree_held.clone());
        let url = |t: &str| format!("https://fast{}.example/", t.trim_start_matches('N'));
        *extra.lock().unwrap() = Some(Box::new(move |r: &Req| {
            let target = r.session.as_deref().and_then(|s| f.target_of(s)).unwrap_or_default();
            match r.method.as_str() {
                "Target.createTarget" => {
                    let id = {
                        let mut n = n.lock().unwrap();
                        *n += 1;
                        format!("N{n}")
                    };
                    f.created(&id, r.params["url"].as_str().unwrap_or(""), "t");
                    // 탭이 다 붙은 뒤에 답한다(붙음의 끝 `finish_attach`가 창 번호를 묻는다)
                    let (f, a, rid) = (f.clone(), a.clone(), r.id);
                    std::thread::spawn(move || {
                        let end = Instant::now() + Duration::from_secs(5);
                        while Instant::now() < end && !f.calls("Browser.getWindowForTarget").iter().any(|c| c.params["targetId"] == id.as_str()) {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        std::thread::sleep(Duration::from_millis(200));
                        if id == "N2" {
                            *a.lock().unwrap() = true;
                        }
                        f.complete(rid, Reply::Ok(json!({ "targetId": id })));
                    });
                    Some(Reply::Pending)
                }
                // 자리를 맡긴 뒤 N2의 프레임 트리 읽기는 붙들어 둔다(그 사이 커밋이 온다)
                "Page.getFrameTree" if target.starts_with('N') => {
                    if target == "N2" && *a.lock().unwrap() && th.lock().unwrap().is_none() {
                        *th.lock().unwrap() = Some(r.id);
                        return Some(Reply::Pending);
                    }
                    Some(Reply::Ok(json!({ "frameTree": { "frame": { "id": target, "loaderId": "L1", "url": url(&target) } } })))
                }
                "Runtime.evaluate" if r.params["expression"].as_str().is_some_and(|e| e.starts_with(&format!("({})(", crate::js::SCROLL_TO))) => {
                    f.set_metrics(&target, json!({ "href": url(&target), "x": 0, "y": 600, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false }));
                    None
                }
                _ => None,
            }
        }));
        let tabs = vec![
            SavedTab { url: url("N1"), title: "1".into(), active: true, scroll: Some((0, 600)), ..Default::default() },
            SavedTab { url: url("N2"), title: "2".into(), keep: true, scroll: Some((0, 600)), ..Default::default() },
        ];
        let restoring = {
            let ctl = ctl.clone();
            tokio::spawn(async move { ctl.0.restore_saved(&window(tabs)).await })
        };
        assert!(until(|| ctl.session_of("N1").is_ok_and(|s1| !calls_of(&fb, &s1, crate::js::SCROLL_TO).is_empty())).await, "the page that committed unseen was restored");
        assert!(until(|| tree_held.lock().unwrap().is_some()).await, "N2's current document was read from the frame tree after its position was registered");
        let s2 = ctl.session_of("N2").unwrap();
        fb.emit(Some(&s2), "Page.frameNavigated", json!({ "frame": { "id": "N2", "loaderId": "L1", "url": url("N2") }, "type": "Navigation" }));
        assert!(until(|| !calls_of(&fb, &s2, crate::js::SCROLL_TO).is_empty()).await, "the commit started N2's restore");
        let tree = json!({ "frameTree": { "frame": { "id": "N2", "loaderId": "L1", "url": url("N2") } } });
        fb.complete(tree_held.lock().unwrap().unwrap(), Reply::Ok(tree));
        restoring.await.unwrap();
        assert!(until(|| ctl.0.st.lock().unwrap().restore.is_empty()).await, "both restores finished");
        let once = [format!("({})(0,600)", crate::js::SCROLL_TO)];
        assert_eq!(calls_of(&fb, &ctl.session_of("N1").unwrap(), crate::js::SCROLL_TO), once, "the page that committed unseen is restored, once");
        assert_eq!(calls_of(&fb, &s2, crate::js::SCROLL_TO), once, "the commit and the frame tree read start the restore only once");
    }

    /// 결함(F1): 첫 커밋 전에 멈춘 탭의 맡긴 자리는 기한도 주인도 없이 남아, 같은 탭에서 나중에 연 다른 글이 그 자리(2400)로 뛰었다.
    /// 맡긴 자리는 그 탭의 첫 진짜 커밋이 쓴다: 같은 사이트면(스킴·"www." 차이, 사이트 안 리다이렉트 포함) 맞추고, 아니면 버린 뒤 다시 살아나지 않는다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_saved_position_is_used_only_by_the_first_page_to_commit_and_only_on_its_own_site() {
        let (ctl, fb) = start(Extra::default()).await;
        let a = SavedTab { url: "https://www.news.example/a".into(), title: "a".into(), active: true, scroll: Some((0, 600)), ..Default::default() };
        let b = SavedTab { url: "https://article.example/long".into(), title: "b".into(), keep: true, scroll: Some((0, 2400)), ..Default::default() };
        ctl.0.restore_saved(&window(vec![a, b])).await;
        let id_of = |u: &str| ctl.list_tabs().into_iter().find(|t| t.url == u).map(|t| t.id).expect("opened live");
        let (ia, ib) = (id_of("https://www.news.example/a"), id_of("https://article.example/long"));
        let (sa, sb) = (ctl.session_of(&ia).unwrap(), ctl.session_of(&ib).unwrap());
        // 같은 사이트 안에서 리다이렉트로 닿은 문서는 맞춘다
        fb.emit(Some(&sa), "Page.frameNavigated", json!({ "frame": { "id": ia, "loaderId": "L1", "url": "http://news.example/a?amp=1" }, "type": "Navigation" }));
        assert!(until(|| calls_of(&fb, &sa, crate::js::SCROLL_TO).iter().any(|e| e.ends_with("(0,600)"))).await, "a redirect within the saved site was restored");
        // 멈춘 글 대신 사용자가 연 다른 사이트의 글: 맞추지 않고 맡긴 자리를 버린다
        fb.emit(Some(&sb), "Page.frameNavigated", json!({ "frame": { "id": ib, "loaderId": "L1", "url": "https://other.example/story" }, "type": "Navigation" }));
        assert!(until(|| !ctl.0.st.lock().unwrap().restore.contains_key(&ib)).await, "the saved position was dropped by the first real commit");
        // 그 뒤에 원래 사이트로 가도 되살아나지 않는다
        fb.emit(Some(&sb), "Page.frameNavigated", json!({ "frame": { "id": ib, "loaderId": "L2", "url": "https://article.example/long" }, "type": "Navigation" }));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(calls_of(&fb, &sb, crate::js::SCROLL_TO).is_empty(), "the unrelated page was not scrolled to the saved position");
    }

    /// 결함(S3): 끝내기 직전의 갱신은 동결 탭의 읽던 자리만 다시 읽었다. 살아 있는 탭의 자리는 주기 작업이 보이는 탭만 읽어, 이번 실행에 보지 않은 탭은 자리 없이 저장됐다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quitting_saves_the_current_scroll_of_live_tabs() {
        let (ctl, fb) = start(Extra::default()).await;
        fb.created("L", "https://live.example/", "l");
        assert!(until(|| ctl.list_tabs().iter().any(|t| t.id == "L" && t.attached)).await);
        fb.set_metrics("L", json!({ "href": "https://live.example/", "x": 0, "y": 900, "vw": 1000, "vh": 800, "dpr": 1, "vis": "hidden", "ready": "complete", "us": false }));
        ctl.0.session_ready.store(true, std::sync::atomic::Ordering::SeqCst);
        ctl.0.refresh_for_quit(3000).await;
        let saved = ctl.0.snapshot().windows.into_iter().flat_map(|w| w.tabs).find(|t| t.url == "https://live.example/").expect("saved");
        assert_eq!(saved.scroll, Some((0, 900)));
    }

    /// 결함(S4): 반쯤(800)에서 얼린 복사본을 맨 위로 올려 읽다 끝내면, 다음 실행이 맨 위(0, 0)를 "모름"으로 보고 버려 복사본이 다시 반쯤에서 열렸다.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_copy_read_back_at_the_top_reopens_at_the_top() {
        let (ctl, _fb) = start(Extra::default()).await;
        save_copy(&ctl, "cpB", "https://long.example/", (0, 800), Fidelity::default());
        let fg = SavedTab { url: "https://front.example/".into(), title: "f".into(), active: true, ..Default::default() };
        let bg = SavedTab { url: "https://long.example/".into(), title: "l".into(), copy: Some("cpB".into()), scroll: Some((0, 0)), post: true, ..Default::default() };
        ctl.0.restore_saved(&window(vec![fg, bg])).await;
        // N2: the background tab (opened second)
        let resume = || {
            let st = ctl.0.st.lock().unwrap();
            st.frozen.get("N2").filter(|f| f.copy == "cpB").and_then(|f| f.resume).or_else(|| st.reading_at.get(&("N2".to_string(), "cpB".to_string())).copied())
        };
        assert!(until(|| resume().is_some()).await, "no reading position was handed to the copy");
        assert_eq!(resume(), Some((0, 0)));
    }
}
