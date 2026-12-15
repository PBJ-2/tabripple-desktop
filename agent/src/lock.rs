//! 설정 잠금: `agent.json`과 허락한 프로그램 목록(`agent-clients.json`)을 앱 밖의 프로그램이 몰래 고쳐 보호를 풀지 못하게 한다.
//!
//! 두 파일은 사용자가 읽을 수 있는 평문으로 그대로 두고(앱이 꺼졌을 때 `tabripple clients`가 이 파일을 보여 준다), "사용자가 마지막으로 정한 값"은 키체인 기록에 따로 둔다
//! (`tabripple_core::seal`). 앱이 설정 화면에서 저장하거나 새 프로그램을 허락할 때 기록을 먼저 바꾸고 파일을 같은 값으로 쓴다. 앱은 요청마다 파일을 읽어 기록과 견준다.
//! 기준이 파일이 아니라 키체인이라서, 파일을 지우거나 비워 쓰거나 옛 내용으로 되돌려도(재생) 기준은 그대로다.
//! - 설정(`agent.json`): 파일이 기록과 다르면 접근을 넓히거나 보호를 줄이는 변경은 버리고 기록한 값을 쓴다. 좁히는 변경은 받는다
//!   (`AgentSettings::merge_untrusted`). 기준이 없으면(기록이 깨졌거나 키체인을 못 쓴다) 기본값이 기준이다. 경고에는 항목 이름만 남기고 값과 주소는 없다.
//! - 허락 목록: 허락과 취소의 기준은 기록뿐이다. 파일은 기록의 사본일 뿐이라, 파일에서 항목이 빠졌어도 취소로 읽지 않고 기록대로 파일을 다시 쓴다
//!   (허락을 기록한 직후 파일을 쓰기 전에 멈춰도 허락이 사라지지 않는다). 파일에만 있는 항목은 버린다. 취소는 앱 안에서만 한다(설정 화면, 또는
//!   `tabripple clients revoke`가 실행 중인 앱에 부탁한다): 앱이 꺼진 사이 파일을 고치거나 옛 파일을 되돌려 놓는 일로는 취소도 되살림도 일어나지 않는다.
//! - 이 판의 첫 실행(기록이 없고 앱이 이 폴더에서 돈 적도 없다)에는 있던 파일을 한 번 받아들여 기록한다(두 파일을 키체인에 한 번에 써서 일부만 남지 않는다).
//!   그 뒤로는 기록이 없으면 믿지 않는다.
//! - 키체인을 못 쓰는 실행: 이번 실행에서 저장한 값을 메모리에서만 믿고, 설정 파일도 쓰지 않는다(다음에 키체인이 돌아왔을 때 파일이 기준을 앞서 나가거나
//!   파일에서 빠진 허락이 취소로 읽히지 않게). 저장한 값이 없으면 기본값이 기준이다.
//! 잠금을 걸지 않은 `Agent`(`set_sealer`를 부르지 않은 라이브러리·시험)는 예전처럼 파일을 그대로 쓴다. 앱은 늘 건다.
//! 판단은 `Sealer`를 받는 함수들(`read_settings`, `read_clients`, …)에 있고 `Agent`의 메서드는 이를 부르기만 한다.
use crate::agent::Agent;
use crate::pairing::{Approved, ClientId, Store};
use crate::settings::{AgentSettings, DEFAULTS_VERSION, migrate_defaults_json, preserve_old_defaults_json};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tabripple_core::seal::{Baseline, Sealer};

const SETTINGS_LABEL: &str = "agent-settings";
const CLIENTS_LABEL: &str = "agent-clients";
/// 기본값 이행을 마친 번호를 두는 키체인 기록 항목(`AgentSettings`의 `DEFAULTS_VERSION`).
const VERSION_LABEL: &str = "agent-settings-version";
pub const SETTINGS_FILE: &str = "agent.json";

/// 설정 화면이 보여 줄 에이전트 설정의 상태.
#[derive(Debug, Clone)]
pub struct SettingsState {
    /// 지금 실제로 쓰는 값.
    pub effective: AgentSettings,
    /// 앱 밖에서 바뀐 파일의 값 중 적용하지 않은 항목 이름(`agent.json`의 키).
    pub ignored: Vec<&'static str>,
    /// 설정 잠금을 거는 중인가(앱).
    pub locked: bool,
    /// 키체인 기록이 있어 저장한 값이 다음 실행에도 이어진다(false면 이번 실행 동안만).
    pub sealed_on_disk: bool,
}

/// 값을 기록한다. 키체인에 썼으면 true, 키체인을 못 쓰는 실행이라 메모리에만 두었으면 false.
fn record(sealer: &Sealer, label: &str, json: Result<String, serde_json::Error>) -> io::Result<bool> {
    sealer.commit(label, json.map_err(io::Error::other)?.as_bytes())
}

/// 이 판의 첫 실행이면 지금 있는 두 파일을 한 번 받아들여 기록한다. 끝나면 이행을 마친 것으로 표시한다.
/// 기본값이 켬으로 바뀐 세 항목은 같은 기록에서 한 번만 옮긴다(`AgentSettings`의 `migrate_defaults_json`): 기록한 설정이 옛 기본값(꺼짐) 그대로면 켬으로 옮기고,
/// 켜 둔 값이나 다른 항목은 그대로 둔다. 번호를 같은 기록에 남기므로 옮긴 뒤 사용자가 화면에서 끈 값은 다음 실행에서 다시 켜지지 않는다.
/// 키체인을 못 쓰는 실행은 번호를 남길 수 없어 아무것도 옮기지 않고 다음 실행에서 다시 본다.
/// 모든 값은 키체인에 한 번에 쓴다: 쓰다 멈춰도 한쪽만 기록된 채 남아 다음 실행에서 다른 쪽을 믿지 못하게 되는 일이 없다(쓰지 못했으면 다음 실행에서 처음부터 다시 한다).
pub fn migrate(dir: &Path, clients_file: &Path, sealer: &Sealer) {
    // 이행하는 사이에 들어온 허락·저장이 옛 파일 내용으로 덮이지 않게, 기준을 확인하는 데서 기록하기까지를 한 거래로 묶는다
    let _txn = txn();
    let settings = dir.join(SETTINGS_FILE);
    let mut items: Vec<(&str, String)> = Vec::new();
    let mut complete = true;
    // 기본값 이행(`allow_local_urls`·`control_user_tabs`·`allow_eval`의 기본이 꺼짐에서 켬으로 바뀌었다): 번호가 아직 현재가 아니면 같은 기록에 함께 쓴다
    let from = defaults_version(sealer);
    let migrating_defaults = sealer.available() && from < DEFAULTS_VERSION;
    let mut moved: Vec<&str> = Vec::new();
    match sealer.baseline(SETTINGS_LABEL) {
        Baseline::Migrate => {
            // 파일을 구조체로 읽으면 빠진 키가 새 기본값으로 채워진다: 옛 판이 쓰던 값(읽기를 꺼 둔 사용자의 조작 꺼짐)은 그 전에 날것의 JSON에서 지킨다
            let mut raw = std::fs::read_to_string(&settings).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
            if let (true, Some(raw)) = (migrating_defaults, raw.as_mut()) {
                preserve_old_defaults_json(raw, from);
            }
            let current = raw.and_then(|v| serde_json::from_value::<AgentSettings>(v).ok()).unwrap_or_default();
            match serde_json::to_value(&current) {
                Ok(mut v) => {
                    if migrating_defaults {
                        moved = migrate_defaults_json(&mut v, from);
                    }
                    items.push((SETTINGS_LABEL, v.to_string()));
                }
                Err(_) => complete = false,
            }
        }
        // 이미 기록한 설정: 옛 기본값 그대로인 항목만 옮긴다(사용자가 켜 둔 값과 다른 항목은 그대로)
        Baseline::Sealed(p) if migrating_defaults => {
            if let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&p) {
                let before = v.clone();
                moved = migrate_defaults_json(&mut v, from);
                // 옮긴 항목이 없어도 지킨 값(빠진 키에 적은 옛 기본값)이 있으면 기록한다
                if v != before {
                    items.push((SETTINGS_LABEL, v.to_string()));
                }
            }
        }
        _ => {}
    }
    if sealer.baseline(CLIENTS_LABEL) == Baseline::Migrate {
        match serde_json::to_string(&Store::load(clients_file)) {
            Ok(json) => items.push((CLIENTS_LABEL, json)),
            Err(_) => complete = false,
        }
    }
    if migrating_defaults {
        items.push((VERSION_LABEL, DEFAULTS_VERSION.to_string()));
    }
    if complete && !items.is_empty() {
        let items: Vec<(&str, &[u8])> = items.iter().map(|(label, json)| (*label, json.as_bytes())).collect();
        match sealer.commit_many(&items) {
            Ok(_) => {
                if migrating_defaults {
                    migrate_defaults_file(dir, from);
                }
                if !moved.is_empty() {
                    tabripple_core::trace::log(format!("agent: settings defaults migrated: {}", moved.join(", ")));
                }
            }
            Err(e) => tabripple_core::trace::log(format!("agent: could not record the first-run settings: {e}")),
        }
    }
    sealer.finish_migration();
}

/// 기본값 이행을 마친 번호(키체인 기록). 없거나 읽지 못하면 0(이행 전).
fn defaults_version(sealer: &Sealer) -> u32 {
    match sealer.baseline(VERSION_LABEL) {
        Baseline::Sealed(p) => std::str::from_utf8(&p).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0),
        _ => 0,
    }
}

/// 설정 파일에도 같은 이행을 적용한다: 옛 기본값(꺼짐)과 같은 세 항목만 켬으로 옮긴다. 그 밖의 항목은 바꾸지 않고(바깥에서 고친 파일이 이행을 빌려
/// 다른 항목을 넓힐 수 없다), 이 세 항목도 읽을 때는 어차피 기록한 값과 겹쳐서 쓴다(`merge_untrusted`). 파일이 없거나 읽을 수 없으면 아무것도 하지 않는다.
fn migrate_defaults_file(dir: &Path, from: u32) {
    let path = dir.join(SETTINGS_FILE);
    let Some(mut v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
    // 옮긴 항목 이름이 없어도 값이 바뀌었으면(빠진 키에 지킨 옛 기본값을 적었다) 써야 한다: 아니면 다음에 읽을 때 새 기본값이 그 키를 채워 지킨 값이 사라진다
    let before = v.clone();
    migrate_defaults_json(&mut v, from);
    if v == before {
        return;
    }
    if let Err(e) = serde_json::to_string_pretty(&v).map_err(io::Error::other).and_then(|text| tabripple_core::vault::write_private(&path, text.as_bytes())) {
        tabripple_core::trace::log(format!("agent: could not rewrite {SETTINGS_FILE} after the defaults migration: {e}"));
    }
}

/// 지금 쓰는 에이전트 설정을 정한다(파일과 기록한 값을 견준다). 잠금이 없으면 파일 그대로.
pub fn read_settings(dir: &Path, sealer: Option<&Sealer>) -> SettingsState {
    let path = dir.join(SETTINGS_FILE);
    let Some(sealer) = sealer else {
        return SettingsState { effective: AgentSettings::load(&path), ignored: Vec::new(), locked: false, sealed_on_disk: false };
    };
    let file = AgentSettings::read_file(&path);
    let sealed_on_disk = sealer.available();
    let base = match sealer.baseline(SETTINGS_LABEL) {
        Baseline::Sealed(p) => {
            let base = serde_json::from_slice(&p).unwrap_or_default();
            // 키체인을 못 쓰는 실행의 기준은 이번 실행에서 화면이 저장한 값이다. 이때는 파일을 쓰지 않으므로 파일은 옛것일 뿐 입력이 아니다
            if !sealer.available() {
                return SettingsState { effective: base, ignored: Vec::new(), locked: true, sealed_on_disk };
            }
            base
        }
        // 이 판의 첫 실행: 지금 파일을 받아들인다(`migrate`가 곧 기록한다)
        Baseline::Migrate => return SettingsState { effective: file.unwrap_or_default(), ignored: Vec::new(), locked: true, sealed_on_disk },
        Baseline::Untrusted => AgentSettings::default(),
    };
    let (effective, ignored) = match file {
        Some(f) => f.merge_untrusted(&base),
        None => (base, Vec::new()),
    };
    if ignored.is_empty() {
        sealer.settle("agent.json");
    } else {
        // 항목 이름만 남긴다(값과 주소는 없다)
        sealer.warn_once("agent.json", &format!("changed outside the app; kept the saved values for: {}", ignored.join(", ")));
    }
    SettingsState { effective, ignored, locked: true, sealed_on_disk }
}

/// 에이전트 설정을 저장한다(설정 화면에서 사용자가 눌렀을 때만 부른다): 기록하고 `agent.json`도 같은 값으로 쓴다.
/// 기록까지 했으면 true. 키체인을 못 써 이번 실행 동안만 믿는 값이면 false이고, 이때는 `agent.json`을 쓰지 않는다.
/// 기록하지 못하면 오류이고 아무것도 바뀌지 않는다.
pub fn write_settings(dir: &Path, sealer: Option<&Sealer>, s: &AgentSettings) -> io::Result<bool> {
    let _txn = txn();
    write_settings_locked(dir, sealer, s)
}

/// 지금 쓰는 설정을 읽어 `f`로 새 값을 만들고 저장한다. 읽기부터 기록·파일 쓰기까지를 한 거래로 묶어, 겹친 저장이 서로의 결과를 덮지 않는다.
/// `f`가 거절하면 아무것도 바뀌지 않고 그 거절을 돌려준다. 저장 결과는 `write_settings`와 같다. `f` 안에서 이 모듈의 쓰기 함수를 부르면 안 된다(거래 잠금이 겹쳐 멈춘다).
pub fn update_settings<E>(dir: &Path, sealer: Option<&Sealer>, f: impl FnOnce(&AgentSettings) -> Result<AgentSettings, E>) -> Result<io::Result<bool>, E> {
    let _txn = txn();
    let current = read_settings(dir, sealer).effective;
    let next = f(&current)?;
    Ok(write_settings_locked(dir, sealer, &next))
}

fn write_settings_locked(dir: &Path, sealer: Option<&Sealer>, s: &AgentSettings) -> io::Result<bool> {
    let path = dir.join(SETTINGS_FILE);
    let text = serde_json::to_string_pretty(s).map_err(io::Error::other)?;
    let recorded = match sealer {
        Some(sealer) => {
            if !record(sealer, SETTINGS_LABEL, serde_json::to_string(s))? {
                return Ok(false);
            }
            true
        }
        None => false,
    };
    tabripple_core::vault::write_private(&path, text.as_bytes())?;
    Ok(recorded)
}

/// 허락한 프로그램 목록: 기록한 목록과 파일의 교집합, 그리고 파일에만 있어 무시한 항목 수.
pub fn read_clients(file: &Path, sealer: Option<&Sealer>) -> (Store, usize) {
    let (store, ignored, repair) = inspect_clients(file, sealer);
    if repair.is_none() {
        return (store, ignored);
    }
    // 파일을 기록대로 다시 쓰는 일은 거래 안에서 한다: 그 사이 다른 거래가 더 새 목록을 쓴 뒤에 옛 목록으로 덮어쓰지 않게, 잠근 뒤 기록을 다시 읽어 쓴다
    let _txn = txn();
    let (store, ignored, repair) = inspect_clients(file, sealer);
    if let Some(sealed) = repair {
        mirror_clients(file, &sealed);
    }
    (store, ignored)
}

/// `read_clients`의 판단 부분(파일을 고치지 않는다). 세 번째 값은 파일을 다시 써야 할 때 그 기록의 목록이다.
fn inspect_clients(file: &Path, sealer: Option<&Sealer>) -> (Store, usize, Option<Store>) {
    let raw = Store::load(file);
    let Some(sealer) = sealer else { return (raw, 0, None) };
    let mut repair = None;
    let (store, ignored) = match sealer.baseline(CLIENTS_LABEL) {
        // 키체인을 못 쓰는 실행: 이번 실행에서 허락한 목록이 전부다(파일은 쓰지 않았다)
        Baseline::Sealed(p) if !sealer.available() => (serde_json::from_slice(&p).unwrap_or_default(), 0),
        Baseline::Sealed(p) => {
            // 허락은 기록한 목록 그대로다. 파일은 사본이라 파일에서 빠진 항목은 취소가 아니다(파일을 쓰기 전에 멈췄거나 누가 파일을 고친 것).
            // 항목의 내용도 기록한 쪽을 쓴다(파일에서 이름·경로를 바꿔 치지 못하게). 파일에만 있는 항목은 허락으로 치지 않는다
            let parsed: Option<Store> = serde_json::from_slice(&p).ok();
            let sealed = parsed.clone().unwrap_or_default();
            let extra = raw.clients.iter().filter(|c| !sealed.approved(&c.key)).count();
            // 기록에 있는 항목이 파일에 없거나 다르면 파일을 기록대로 다시 쓴다(기록이 읽히지 않을 때는 건드리지 않는다)
            if parsed.is_some() && sealed.clients.iter().any(|c| !raw.clients.contains(c)) {
                repair = Some(sealed.clone());
            }
            (sealed, extra)
        }
        Baseline::Migrate => (raw, 0),
        Baseline::Untrusted => {
            let n = raw.clients.len();
            (Store::default(), n)
        }
    };
    if ignored == 0 {
        sealer.settle("agent-clients.json");
    } else {
        sealer.warn_once("agent-clients.json", &format!("changed outside the app; ignored {ignored} entries that were not approved in the app"));
    }
    (store, ignored, repair)
}

/// 허락 목록을 저장한다(확인 창에서 허용했거나 설정 화면에서 취소했다): 기록하고 파일도 같은 값으로 쓴다.
/// 키체인을 못 쓰는 실행에서는 메모리에만 두고 파일을 쓰지 않는다(파일에서 빠진 허락이 다음 실행에 취소로 읽히지 않게).
/// 기록까지 했으면 파일을 쓰지 못해도 저장은 성공이다: 기준은 기록이고, 파일은 다음에 읽을 때 기록대로 다시 쓴다.
/// 목록을 읽어 고친 뒤 저장하는 일은 `update_clients`로 한다: 이 함수만으로는 읽기와 쓰기 사이에 다른 변경이 끼어들 수 있다.
pub fn write_clients(file: &Path, sealer: Option<&Sealer>, store: &Store) -> io::Result<()> {
    let _txn = txn();
    write_clients_locked(file, sealer, store)
}

/// 목록을 읽어 `f`로 고치고 저장한다. 읽기부터 기록·파일 쓰기까지를 한 거래로 묶어, 겹친 허락·취소가 서로의 결과를 덮지 않는다
/// (둘이 같은 목록을 읽은 뒤 나중에 쓴 쪽이 옛 목록을 기록해, 먼저 취소한 허락이 묻지 않고 되살아나는 일이 없다).
/// `f`가 거절하면 아무것도 바뀌지 않고 그 거절을 돌려준다. `f` 안에서 이 모듈의 쓰기 함수를 부르면 안 된다(거래 잠금이 겹쳐 멈춘다).
pub fn update_clients<T, E>(file: &Path, sealer: Option<&Sealer>, f: impl FnOnce(&mut Store) -> Result<T, E>) -> Result<io::Result<T>, E> {
    let _txn = txn();
    let (mut store, _, _) = inspect_clients(file, sealer);
    let out = f(&mut store)?;
    Ok(write_clients_locked(file, sealer, &store).map(|()| out))
}

fn write_clients_locked(file: &Path, sealer: Option<&Sealer>, store: &Store) -> io::Result<()> {
    let mut recorded = false;
    if let Some(sealer) = sealer {
        if !record(sealer, CLIENTS_LABEL, serde_json::to_string(store))? {
            return Ok(());
        }
        recorded = true;
    }
    let _guard = FILE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    match store.save(file) {
        Err(e) if recorded => {
            tabripple_core::trace::log(format!("agent: could not write {}: {e}; it will be rewritten from the record", file.display()));
            Ok(())
        }
        other => other,
    }
}

/// 허락 파일을 쓰는 동안 다른 스레드가 같은 임시 파일을 건드리지 않게 한다.
static FILE_WRITE: Mutex<()> = Mutex::new(());

/// 허락 목록·설정을 바꾸는 거래의 잠금: 읽기 → 고치기 → 키체인 기록 → 파일 쓰기를 한 번에 하나씩만 한다(기록하는 쪽은 `Sealer`의 잠금이 한 번의 기록만 지키므로 그 앞뒤를 여기서 묶는다).
/// 순서는 늘 `TXN` → `FILE_WRITE`다. 거래 안에서 다시 `txn()`을 부르면 멈추므로, 거래의 본문(`*_locked`)끼리만 부른다.
static TXN: Mutex<()> = Mutex::new(());

fn txn() -> std::sync::MutexGuard<'static, ()> {
    TXN.lock().unwrap_or_else(|e| e.into_inner())
}

/// 허락 파일을 기록대로 다시 쓴다(사본 고치기). 실패해도 허락 판단에는 영향이 없으니 이유만 로그에 남긴다.
fn mirror_clients(file: &Path, store: &Store) {
    let _guard = FILE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = store.save(file) {
        tabripple_core::trace::log(format!("agent: could not repair {}: {e}", file.display()));
    }
}

/// 허락 하나를 취소한다. `id`는 목록의 짧은 id. 취소한 항목을 돌려준다.
pub fn revoke_client(file: &Path, sealer: Option<&Sealer>, id: &str) -> Result<Approved, String> {
    let q = id.trim().to_ascii_lowercase();
    update_clients(file, sealer, |store| {
        let Some(i) = store.clients.iter().position(|c| c.id == q) else { return Err(format!("no approved client with id {q:?}")) };
        Ok(store.clients.remove(i))
    })?
    .map_err(|e| format!("could not write {}: {e}", file.display()))
}

/// 허락을 취소한다(명령줄이 앱에 부탁한 취소). `which`는 id(앞부분만 줘도 된다) 또는 `all`. 취소한 항목들을 돌려준다.
pub fn revoke_clients(file: &Path, sealer: Option<&Sealer>, which: &str) -> Result<Vec<Approved>, String> {
    update_clients(file, sealer, |store| crate::pairing::take_revoked(store, which))?.map_err(|e| format!("could not record the revocation: {e}"))
}

/// 허락 하나를 더한다(확인 창에서 허용했다). 이미 있으면 그대로 둔다.
pub fn approve_client(file: &Path, sealer: Option<&Sealer>, c: &ClientId, now: u64) -> io::Result<()> {
    update_clients(file, sealer, |store| {
        store.add(c, now);
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap_or_else(|never| match never {})
}

impl Agent {
    /// 설정 잠금을 건다(앱이 시작할 때 한 번). 이 판의 첫 실행이면 지금 파일을 한 번 받아들여 기록한다.
    pub fn set_sealer(&self, sealer: Arc<Sealer>) {
        if self.sealer.set(sealer.clone()).is_ok() {
            migrate(&self.dir, self.pairing.store_path(), &sealer);
        }
        self.sync_busy_idle();
    }

    pub(crate) fn sealer(&self) -> Option<&Sealer> {
        self.sealer.get().map(|s| &**s)
    }

    /// 지금 쓰는 에이전트 설정과 앱 밖에서 바뀌어 버린 항목.
    pub fn settings_state(&self) -> SettingsState {
        read_settings(&self.dir, self.sealer())
    }

    /// 저장한 뒤 바뀐 쉬는 시간을 컨트롤러에 바로 알린다(`sync_busy_idle`): AI가 이미 쓴 탭에도 새 값이 적용된다.
    pub fn save_settings(&self, s: &AgentSettings) -> io::Result<bool> {
        let r = write_settings(&self.dir, self.sealer(), s);
        self.sync_busy_idle();
        r
    }

    /// 지금 쓰는 설정에서 출발해 새 설정을 만들어 저장한다(`update_settings`): 설정 화면의 저장처럼 현재 값을 읽고 고쳐 쓰는 일은 이쪽으로 한다.
    /// 저장한 뒤 바뀐 쉬는 시간을 컨트롤러에 바로 알린다(`save_settings`와 같다).
    pub fn update_settings<E>(&self, f: impl FnOnce(&AgentSettings) -> Result<AgentSettings, E>) -> Result<io::Result<bool>, E> {
        let r = update_settings(&self.dir, self.sealer(), f);
        self.sync_busy_idle();
        r
    }

    /// 허락한 프로그램 목록과, 파일에만 있어 무시한 항목 수.
    pub fn approved_clients(&self) -> (Vec<Approved>, usize) {
        let (store, ignored) = read_clients(self.pairing.store_path(), self.sealer());
        (store.clients, ignored)
    }

    pub fn revoke_client(&self, id: &str) -> Result<Approved, String> {
        revoke_client(self.pairing.store_path(), self.sealer(), id)
    }

    /// 허락을 취소한다(`which`는 id 앞부분 또는 `all`). 앱 안에서만 부른다: 설정 화면과, 명령줄이 소켓으로 부탁하는 `agent.clients.revoke`.
    pub fn revoke_clients(&self, which: &str) -> Result<Vec<Approved>, String> {
        revoke_clients(self.pairing.store_path(), self.sealer(), which)
    }

    pub(crate) fn effective_store(&self) -> Store {
        read_clients(self.pairing.store_path(), self.sealer()).0
    }

    /// 확인 창에서 허용한 프로그램을 목록에 더한다(읽기부터 기록까지 한 거래).
    pub(crate) fn approve_client(&self, c: &ClientId, now: u64) {
        if let Err(e) = approve_client(self.pairing.store_path(), self.sealer(), c, now) {
            tabripple_core::trace::log(format!("agent: could not save client approval: {e}"));
        }
    }

    /// 이 프로그램이 지금도 허락돼 있는가(요청마다 부른다).
    pub(crate) fn client_approved(&self, key: &str) -> bool {
        self.effective_store().approved(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consent::ProgramLabel;
    use crate::pairing::ClientId;
    use std::path::PathBuf;
    use tabripple_core::seal::{LedgerStore, MemLedger};

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tra-lock-{tag}-{}-{}", std::process::id(), tabripple_core::util::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn client(name: &str) -> ClientId {
        let label = |n: &str| ProgramLabel { name: n.into(), signature: "개발자 서명 없음".into(), path: format!("/bin/{n}") };
        ClientId { key: format!("path:/bin/{name} <- (none)"), id: format!("{:08x}", crate::pairing::fnv(name) as u32), program: label(name), connector: label("tabripple"), session: format!("{name}:1") }
    }

    fn approve(file: &Path, sealer: Option<&Sealer>, name: &str) {
        let (mut store, _) = read_clients(file, sealer);
        store.add(&client(name), 1);
        write_clients(file, sealer, &store).unwrap();
    }

    fn clients_file(dir: &Path) -> PathBuf {
        dir.join(crate::pairing::STORE_FILE)
    }

    /// 처음 켠 앱: 키체인 기록이 없고 돈 적도 없어 있던 파일을 받아들이고 기록한다.
    fn fresh(dir: &Path, ledger: &Arc<MemLedger>) -> Sealer {
        let s = Sealer::open(ledger.clone(), false);
        migrate(dir, &clients_file(dir), &s);
        s
    }

    /// 다시 켠 앱: 같은 키체인 기록을 이어 받는다.
    fn reopen(ledger: &Arc<MemLedger>) -> Sealer {
        Sealer::open(ledger.clone(), false)
    }

    fn names(mut v: Vec<&'static str>) -> Vec<&'static str> {
        v.sort();
        v
    }

    /// 첫 실행: 기록 없이 있던 agent.json을 한 번 받아들여 기록하고, 그 뒤의 바깥 변경은 받지 않는다.
    #[test]
    fn migration_accepts_an_existing_file_once_and_records_it() {
        let d = dir("migrate");
        let l = Arc::new(MemLedger::default());
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true, "hide_sensitive_sites": true}"#).unwrap();
        let s = Sealer::open(l.clone(), false);
        assert!(read_settings(&d, Some(&s)).effective.allow_eval, "the first run takes the file as it is");
        migrate(&d, &clients_file(&d), &s);
        assert!(s.recorded() && !d.join("agent.json.seal").exists(), "the record is in the keychain, not in a file");
        let st = read_settings(&d, Some(&s));
        assert!(st.effective.allow_eval && st.effective.hide_sensitive_sites && st.ignored.is_empty());
        // 이행을 마친 뒤 파일을 넓히면 버린다
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true, "hide_sensitive_sites": true, "login_sites": ["bank.example"]}"#).unwrap();
        let st = read_settings(&d, Some(&s));
        assert!(st.effective.login_sites.is_empty() && st.effective.allow_eval);
        assert_eq!(st.ignored, vec!["login_sites"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn migration_without_a_file_records_the_defaults() {
        let d = dir("migrate-empty");
        let s = fresh(&d, &Arc::new(MemLedger::default()));
        assert_eq!(read_settings(&d, Some(&s)).effective, AgentSettings::default());
        // 그 뒤에 누가 파일을 만들어 놓아도 넓히는 값은 받지 않는다
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true, "login_sites": ["bank.example"]}"#).unwrap();
        let st = read_settings(&d, Some(&s));
        assert_eq!(st.effective, AgentSettings::default());
        assert_eq!(st.ignored, vec!["login_sites"]);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 이행 이전 판이 쓰던 기본값(세 항목이 꺼짐)을 기준으로 한 설정.
    fn old_defaults() -> AgentSettings {
        AgentSettings { allow_local_urls: false, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() }
    }

    /// 이행 이전 판이 남긴 상태를 만든다: 키체인 기록에는 설정(번호 없음), 파일에도 같은 설정.
    fn old_install(d: &Path, l: &Arc<MemLedger>, s: &AgentSettings) {
        let old = Sealer::open(l.clone(), false);
        old.commit(SETTINGS_LABEL, serde_json::to_string(s).unwrap().as_bytes()).unwrap();
        old.commit(CLIENTS_LABEL, b"{\"clients\":[]}").unwrap();
        std::fs::write(d.join(SETTINGS_FILE), serde_json::to_string_pretty(s).unwrap()).unwrap();
    }

    /// 기본값이 켬으로 바뀐 세 항목: 기록한 값이 옛 기본값(꺼짐) 그대로면 한 번만 켬으로 옮기고(기록과 파일 모두), 다른 항목은 그대로 둔다.
    /// 옮긴 뒤 사용자가 화면에서 끈 값은 다시 시작해도 되돌아가지 않는다.
    #[test]
    fn upgrading_moves_the_old_default_values_once_and_a_later_choice_sticks() {
        let d = dir("defaults-upgrade");
        let l = Arc::new(MemLedger::default());
        let mine = AgentSettings { hide_sensitive_sites: true, login_sites: vec!["x.com".into()], egress_lock_minutes: 30, busy_secs: 7, ..old_defaults() };
        old_install(&d, &l, &mine);
        assert_eq!(defaults_version(&reopen(&l)), 0, "the old install has no migration number");
        let s = reopen(&l);
        migrate(&d, &clients_file(&d), &s);
        let want = AgentSettings { allow_local_urls: true, control_user_tabs: true, allow_eval: true, ..mine.clone() };
        let st = read_settings(&d, Some(&s));
        assert_eq!(st.effective, want, "only the three old defaults moved");
        assert!(st.ignored.is_empty(), "{:?}", st.ignored);
        assert_eq!(AgentSettings::read_file(&d.join(SETTINGS_FILE)).unwrap(), want, "the file follows the record");
        assert_eq!(defaults_version(&reopen(&l)), DEFAULTS_VERSION);
        // 다시 시작해도 같다
        let again = reopen(&l);
        migrate(&d, &clients_file(&d), &again);
        assert_eq!(read_settings(&d, Some(&again)).effective, want);
        // 사용자가 화면에서 둘을 끄면, 이후 시작에서 다시 켜지지 않는다
        let narrowed = AgentSettings { control_user_tabs: false, allow_eval: false, ..want.clone() };
        write_settings(&d, Some(&again), &narrowed).unwrap();
        for _ in 0..2 {
            let next = reopen(&l);
            migrate(&d, &clients_file(&d), &next);
            assert_eq!(read_settings(&d, Some(&next)).effective, narrowed, "an owner's choice after the migration must stay");
            assert_eq!(AgentSettings::read_file(&d.join(SETTINGS_FILE)).unwrap(), narrowed);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// 2판(세 허용을 켠 판)까지 쓴 설치: 기록과 파일에 적힌 쉬는 시간이 옛 기본(30초)이면 한 번만 5분으로 옮기고, 사용자가 고른 값(7초)은 그대로 둔다.
    /// 옮긴 뒤 사용자가 30초를 직접 고르면 다시 시작해도 되돌아가지 않는다.
    #[test]
    fn upgrading_from_version_two_moves_only_the_old_idle_time_default() {
        let at_version_two = |d: &Path, l: &Arc<MemLedger>, busy: u64| {
            let old = Sealer::open(l.clone(), false);
            let s = AgentSettings { busy_secs: busy, hide_sensitive_sites: true, ..AgentSettings::default() };
            old.commit(SETTINGS_LABEL, serde_json::to_string(&s).unwrap().as_bytes()).unwrap();
            old.commit(CLIENTS_LABEL, b"{\"clients\":[]}").unwrap();
            old.commit(VERSION_LABEL, b"2").unwrap();
            std::fs::write(d.join(SETTINGS_FILE), serde_json::to_string_pretty(&s).unwrap()).unwrap();
        };
        let d = dir("busy-default");
        let l = Arc::new(MemLedger::default());
        at_version_two(&d, &l, 30);
        let s = reopen(&l);
        migrate(&d, &clients_file(&d), &s);
        let eff = read_settings(&d, Some(&s)).effective;
        assert_eq!((eff.busy_secs, eff.hide_sensitive_sites), (300, true), "the stored old default became the new default; other settings stayed");
        assert_eq!(AgentSettings::read_file(&d.join(SETTINGS_FILE)).unwrap().busy_secs, 300, "the file follows the record");
        assert_eq!(defaults_version(&reopen(&l)), DEFAULTS_VERSION);
        // 이행 뒤에 사용자가 30초를 고르면 다시 시작해도 30초다
        write_settings(&d, Some(&s), &AgentSettings { busy_secs: 30, ..eff.clone() }).unwrap();
        let again = reopen(&l);
        migrate(&d, &clients_file(&d), &again);
        assert_eq!(read_settings(&d, Some(&again)).effective.busy_secs, 30);
        // 사용자가 고른 7초는 이행에서도 그대로다
        let d2 = dir("busy-chosen");
        let l2 = Arc::new(MemLedger::default());
        at_version_two(&d2, &l2, 7);
        let s2 = reopen(&l2);
        migrate(&d2, &clients_file(&d2), &s2);
        assert_eq!(read_settings(&d2, Some(&s2)).effective.busy_secs, 7);
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(d2);
    }

    /// 옛 기본값이 아닌 값은 그대로다: 이미 켜 둔 값은 켠 채로, 사용자 탭 읽기를 꺼서 탭을 숨긴 사용자는 조작도 켜지 않는다(켜면 탭이 다시 보인다).
    #[test]
    fn explicit_non_default_values_are_kept_by_the_migration() {
        let d = dir("defaults-explicit");
        let l = Arc::new(MemLedger::default());
        let mixed = AgentSettings { allow_local_urls: true, allow_eval: false, control_user_tabs: false, ..AgentSettings::default() };
        old_install(&d, &l, &mixed);
        let s = reopen(&l);
        migrate(&d, &clients_file(&d), &s);
        assert_eq!(read_settings(&d, Some(&s)).effective, AgentSettings::default(), "one on, two old defaults: all on now");
        let d2 = dir("defaults-hidden");
        let l2 = Arc::new(MemLedger::default());
        let hider = AgentSettings { read_user_tabs: false, ..old_defaults() };
        old_install(&d2, &l2, &hider);
        let s2 = reopen(&l2);
        migrate(&d2, &clients_file(&d2), &s2);
        let eff = read_settings(&d2, Some(&s2)).effective;
        assert!(!eff.control_user_tabs && !eff.user_tabs_visible(), "an owner who hid the user tabs must not see them reappear");
        assert!(eff.allow_local_urls && eff.allow_eval);
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(d2);
    }

    /// 옛 판이 쓰던 기본값 위에 부분 파일의 키를 얹은 설정(그 파일을 옛 판이 읽었을 때의 값).
    fn as_old_version_read(partial: &str) -> AgentSettings {
        let mut v = serde_json::to_value(old_defaults()).unwrap();
        for (k, val) in serde_json::from_str::<serde_json::Value>(partial).unwrap().as_object().unwrap() {
            v[k] = val.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    fn file_json(d: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(d.join(SETTINGS_FILE)).unwrap()).unwrap()
    }

    /// 읽기를 꺼 둔 사용자의 부분 파일(`control_user_tabs`가 없다): 옛 판에서는 없는 키가 꺼짐이었다. 이행이 그 값을 기록과 파일에 적어 둬야 한다.
    /// 옮긴 항목이 없어도(`{"read_user_tabs": false}`만 있는 파일) 파일에 쓰지 않으면, 다음에 읽을 때 새 기본값(켬)이 빈 키를 채워 숨기려던 사용자 탭이 조작할 수 있게 된다.
    #[test]
    fn a_partial_file_that_hid_the_user_tabs_keeps_control_off_in_the_record_and_the_file() {
        for partial in [
            r#"{"read_user_tabs": false}"#,
            r#"{"read_user_tabs": false, "busy_secs": 30}"#,
            r#"{"read_user_tabs": false, "allow_eval": false}"#,
            r#"{"read_user_tabs": false, "hide_sensitive_sites": true, "login_sites": ["x.com"]}"#,
        ] {
            // 이행 이전 판의 설치(기록이 있다)와 기록이 아직 없는 첫 실행, 두 길 모두
            for with_record in [true, false] {
                let d = dir("defaults-partial");
                let l = Arc::new(MemLedger::default());
                if with_record {
                    old_install(&d, &l, &as_old_version_read(partial));
                }
                std::fs::write(d.join(SETTINGS_FILE), partial).unwrap();
                let s = reopen(&l);
                migrate(&d, &clients_file(&d), &s);
                let why = format!("{partial} (record: {with_record})");
                let eff = read_settings(&d, Some(&reopen(&l)));
                assert!(!eff.effective.control_user_tabs && !eff.effective.read_user_tabs && !eff.effective.user_tabs_visible(), "the hidden user tabs came back: {why}");
                assert!(eff.ignored.is_empty(), "the file disagrees with the record after the migration: {:?} {why}", eff.ignored);
                // 파일에도 적혔다: 기록 없이 파일만 읽는 쪽도 같은 결과를 얻는다
                assert_eq!(file_json(&d)["control_user_tabs"], serde_json::json!(false), "{why}");
                let loaded = AgentSettings::load(&d.join(SETTINGS_FILE));
                assert!(!loaded.user_tabs_visible() && !loaded.control_user_tabs, "reading the file alone gives control back: {why}");
                // 다른 키는 그대로이고, 옮길 것만 옮겼다
                let file = file_json(&d);
                assert_eq!(file["read_user_tabs"], serde_json::json!(false), "{why}");
                if partial.contains("busy_secs") {
                    assert_eq!(file["busy_secs"], serde_json::json!(300), "{why}");
                }
                if partial.contains("allow_eval") {
                    assert_eq!(file["allow_eval"], serde_json::json!(true), "{why}");
                }
                if partial.contains("login_sites") {
                    assert_eq!(eff.effective.login_sites, vec!["x.com".to_string()], "{why}");
                }
                // 다시 시작해도 같다
                let again = reopen(&l);
                migrate(&d, &clients_file(&d), &again);
                assert_eq!(read_settings(&d, Some(&again)).effective, eff.effective, "{why}");
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }

    /// 읽기를 켜 둔 부분 파일이나 읽기를 끄고 조작도 적어 둔 파일은 지킬 것이 없다: 파일을 다시 쓰지 않는다.
    #[test]
    fn a_partial_file_with_nothing_to_preserve_is_not_rewritten() {
        for partial in [r#"{"read_user_tabs": true, "hide_sensitive_sites": true}"#, r#"{"read_user_tabs": false, "control_user_tabs": false}"#, r#"{"hide_sensitive_sites": true}"#] {
            let d = dir("defaults-partial-same");
            let l = Arc::new(MemLedger::default());
            old_install(&d, &l, &as_old_version_read(partial));
            std::fs::write(d.join(SETTINGS_FILE), partial).unwrap();
            migrate(&d, &clients_file(&d), &reopen(&l));
            assert_eq!(std::fs::read_to_string(d.join(SETTINGS_FILE)).unwrap(), partial, "the file was rewritten for nothing");
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// 이행이 파일을 고치는 길로 쓰이지 않는다: 바깥에서 넣은 넓히는 값(목록)과 줄인 보호는 이행 뒤에도 기록한 값이 이긴다.
    #[test]
    fn the_migration_does_not_let_outside_file_edits_widen_other_settings() {
        let d = dir("defaults-tamper");
        let l = Arc::new(MemLedger::default());
        let sealed = AgentSettings { hide_sensitive_sites: true, hide_user_tab_values: true, egress_lock_minutes: 30, sensitive_sites: vec!["bank.example".into()], ..old_defaults() };
        old_install(&d, &l, &sealed);
        // 이행 전에 앱 밖에서 파일을 고친다: 보호를 끄고, 로그인 허용 사이트를 더하고, 세 항목은 켠 채 둔다
        let tampered = AgentSettings { hide_sensitive_sites: false, hide_user_tab_values: true, egress_lock_minutes: 0, sensitive_sites: vec![], login_sites: vec!["evil.example".into()], ..AgentSettings::default() };
        std::fs::write(d.join(SETTINGS_FILE), serde_json::to_string(&tampered).unwrap()).unwrap();
        let s = reopen(&l);
        migrate(&d, &clients_file(&d), &s);
        let st = read_settings(&d, Some(&s));
        assert!(st.effective.hide_sensitive_sites && st.effective.egress_lock_minutes == 30 && st.effective.sensitive_sites == vec!["bank.example"]);
        assert!(st.effective.login_sites.is_empty(), "a login site added from outside is still refused");
        assert_eq!(names(st.ignored), vec!["egress_lock_minutes", "hide_sensitive_sites", "login_sites", "sensitive_sites"]);
        // 이행 뒤에 파일을 다시 넓혀도 같다
        std::fs::write(d.join(SETTINGS_FILE), serde_json::to_string(&tampered).unwrap()).unwrap();
        let st = read_settings(&d, Some(&reopen(&l)));
        assert!(st.effective.login_sites.is_empty() && st.effective.hide_sensitive_sites);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 첫 설치는 새 기본값으로 시작해 번호를 남기고, 키체인을 못 쓰는 실행이나 기록하지 못한 실행은 아무것도 옮기지 않아 다음 실행이 다시 본다.
    #[test]
    fn a_fresh_install_is_stamped_and_an_unrecorded_migration_is_retried() {
        use std::sync::atomic::Ordering;
        let d = dir("defaults-fresh");
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        assert_eq!(read_settings(&d, Some(&s)).effective, AgentSettings::default());
        assert_eq!(defaults_version(&reopen(&l)), DEFAULTS_VERSION);
        // 키체인을 못 쓰는 실행: 파일을 건드리지 않는다
        let d2 = dir("defaults-nokey");
        let text = serde_json::to_string(&old_defaults()).unwrap();
        std::fs::write(d2.join(SETTINGS_FILE), &text).unwrap();
        migrate(&d2, &clients_file(&d2), &Sealer::unavailable("denied"));
        assert_eq!(std::fs::read_to_string(d2.join(SETTINGS_FILE)).unwrap(), text);
        // 기록이 실패하면 기록도 파일도 그대로이고, 다음 실행이 이행한다
        let d3 = dir("defaults-retry");
        let spy = Arc::new(Spy::default());
        {
            let old = Sealer::open(spy.clone(), false);
            old.commit(SETTINGS_LABEL, serde_json::to_string(&old_defaults()).unwrap().as_bytes()).unwrap();
        }
        std::fs::write(d3.join(SETTINGS_FILE), serde_json::to_string(&old_defaults()).unwrap()).unwrap();
        spy.fail.store(true, Ordering::SeqCst);
        migrate(&d3, &clients_file(&d3), &Sealer::open(spy.clone(), false));
        assert_eq!(AgentSettings::read_file(&d3.join(SETTINGS_FILE)).unwrap(), old_defaults(), "the file waits for the record");
        spy.fail.store(false, Ordering::SeqCst);
        let next = Sealer::open(spy.clone(), false);
        migrate(&d3, &clients_file(&d3), &next);
        assert_eq!(read_settings(&d3, Some(&next)).effective, AgentSettings::default());
        assert_eq!(AgentSettings::read_file(&d3.join(SETTINGS_FILE)).unwrap(), AgentSettings::default());
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(d2);
        let _ = std::fs::remove_dir_all(d3);
    }

    /// 설정 화면의 저장은 기록과 파일을 함께 바꾼다. 다음 실행에서도 그 값이 이어진다.
    #[test]
    fn saved_settings_persist_across_restarts_and_outside_edits_do_not() {
        let d = dir("persist");
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        let wide = AgentSettings { allow_eval: true, control_user_tabs: true, egress_lock_minutes: 30, ..AgentSettings::default() };
        assert!(write_settings(&d, Some(&s), &wide).unwrap());
        // (`control_user_tabs`는 기본이 켬이라, 아래 좁힌 값에서 끈다)
        // 다시 켠 앱
        let again = reopen(&l);
        let st = read_settings(&d, Some(&again));
        assert_eq!(st.effective, wide);
        assert!(st.ignored.is_empty() && st.sealed_on_disk);
        // 사용자가 화면에서 줄이면 파일도 기록도 줄어든다
        let narrow = AgentSettings { egress_lock_minutes: 30, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() };
        write_settings(&d, Some(&again), &narrow).unwrap();
        assert_eq!(read_settings(&d, Some(&reopen(&l))).effective, narrow);
        // 앱 밖에서 이전의 넓은 값을 다시 써도 되돌아가지 않는다
        std::fs::write(d.join(SETTINGS_FILE), serde_json::to_string(&wide).unwrap()).unwrap();
        let st = read_settings(&d, Some(&reopen(&l)));
        assert_eq!(st.effective, narrow);
        assert_eq!(st.ignored, vec!["allow_eval", "control_user_tabs"]);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 높음 1: 사용자가 좁혀 둔 설정은 agent.json을 지우고 `{}`로 새로 써도(봉인 파일을 지워도) 기본값으로 풀리지 않고, 되돌린 항목을 알린다.
    #[test]
    fn deleting_the_files_and_writing_an_empty_object_does_not_restore_narrowed_access() {
        let d = dir("wipe-and-empty");
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        let narrowed = AgentSettings {
            read_user_tabs: false,
            share_user_profile: false,
            isolate_workspaces: true,
            hide_sensitive_sites: true,
            sensitive_sites: vec!["bank.example".into()],
            egress_lock_minutes: 30,
            ..AgentSettings::default()
        };
        write_settings(&d, Some(&s), &narrowed).unwrap();
        // 같은 실행에서도, 다시 켠 앱에서도 같다
        for sealer in [&s, &reopen(&l)] {
            std::fs::remove_file(d.join(SETTINGS_FILE)).ok();
            std::fs::write(d.join(SETTINGS_FILE), "{}").unwrap();
            let st = read_settings(&d, Some(sealer));
            assert_eq!(st.effective, narrowed, "the empty file must not widen anything");
            assert_eq!(
                names(st.ignored),
                vec!["egress_lock_minutes", "hide_sensitive_sites", "isolate_workspaces", "read_user_tabs", "sensitive_sites", "share_user_profile"],
                "the user is told what was put back"
            );
        }
        // 파일이 없거나 깨져 있어도 기록한 값이 이긴다
        std::fs::remove_file(d.join(SETTINGS_FILE)).unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective, narrowed);
        std::fs::write(d.join(SETTINGS_FILE), "not json").unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective, narrowed);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 높음 2: 넓을 때 복사해 둔 agent.json·agent-clients.json을 사용자가 좁히거나 취소한 뒤 되돌려 놓아도(같은 실행이든 다시 켠 뒤든) 기준이 이긴다.
    #[test]
    fn replaying_an_older_copy_of_the_files_does_not_widen_or_revive() {
        let d = dir("replay");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        let wide = AgentSettings { allow_eval: true, allow_local_urls: true, control_user_tabs: true, login_sites: vec!["x.com".into()], ..AgentSettings::default() };
        write_settings(&d, Some(&s), &wide).unwrap();
        approve(&file, Some(&s), "claude");
        approve(&file, Some(&s), "codex");
        // 프로그램이 넓은 때의 파일을 복사해 둔다
        let saved_settings = std::fs::read(d.join(SETTINGS_FILE)).unwrap();
        let saved_clients = std::fs::read(&file).unwrap();
        // 사용자가 좁히고 codex를 취소한다
        let narrow = AgentSettings { allow_local_urls: false, control_user_tabs: false, allow_eval: false, ..AgentSettings::default() };
        write_settings(&d, Some(&s), &narrow).unwrap();
        revoke_client(&file, Some(&s), &client("codex").id).unwrap();
        // 복사해 둔 파일을 통째로 되돌려 놓는다
        for sealer in [&s, &reopen(&l)] {
            std::fs::write(d.join(SETTINGS_FILE), &saved_settings).unwrap();
            std::fs::write(&file, &saved_clients).unwrap();
            let st = read_settings(&d, Some(sealer));
            assert_eq!(st.effective, narrow, "an older copy of agent.json must not widen access");
            assert_eq!(names(st.ignored), vec!["allow_eval", "allow_local_urls", "control_user_tabs", "login_sites"]);
            let (store, ignored) = read_clients(&file, Some(sealer));
            assert!(store.approved(&client("claude").key), "the program the user kept is still approved");
            assert!(!store.approved(&client("codex").key), "a revoked program must not come back");
            assert_eq!(ignored, 1);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// 키체인 기록이 사라졌어도 앱이 이 폴더에서 돈 적이 있으면(금고의 표식) 처음 실행으로 오인하지 않는다: 파일의 넓히는 값을 받지 않는다.
    #[test]
    fn a_vanished_record_is_not_a_first_run_after_the_app_has_run() {
        let d = dir("record-gone");
        std::fs::write(d.join(SETTINGS_FILE), r#"{"login_sites": ["bank.example"], "hide_user_tab_values": true}"#).unwrap();
        let mut old = Store::default();
        old.add(&client("claude"), 1);
        old.save(&clients_file(&d)).unwrap();
        let s = Sealer::open(Arc::new(MemLedger::default()), true);
        migrate(&d, &clients_file(&d), &s);
        let st = read_settings(&d, Some(&s));
        assert!(st.effective.login_sites.is_empty(), "a wide value cannot be verified without the record");
        assert!(st.effective.hide_user_tab_values, "narrowing is always fine");
        assert_eq!(st.ignored, vec!["login_sites"]);
        let (store, ignored) = read_clients(&clients_file(&d), Some(&s));
        assert!(store.clients.is_empty() && ignored == 1);
        // 사용자가 화면에서 저장하면 그때부터 그 값이 기준이다
        let mine = AgentSettings { login_sites: vec!["bank.example".into()], ..AgentSettings::default() };
        write_settings(&d, Some(&s), &mine).unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective.login_sites, vec!["bank.example"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_missing_or_broken_file_keeps_the_recorded_values() {
        let d = dir("file-gone");
        let s = fresh(&d, &Arc::new(MemLedger::default()));
        let sealed = AgentSettings { hide_sensitive_sites: true, allow_eval: true, ..AgentSettings::default() };
        write_settings(&d, Some(&s), &sealed).unwrap();
        std::fs::remove_file(d.join(SETTINGS_FILE)).unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective, sealed);
        std::fs::write(d.join(SETTINGS_FILE), "not json").unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective, sealed);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 중간 4: 키체인을 못 쓰면 파일의 넓히는 값은 믿을 수 없어 기본값을 쓰고, 이번 실행에서 화면이 저장한 값은 쓰되 파일은 건드리지 않는다.
    #[test]
    fn without_a_keychain_saves_stay_in_memory_and_no_file_is_written() {
        let d = dir("nokey");
        let on_disk = r#"{"allow_eval": true, "login_sites": ["a.com"]}"#;
        std::fs::write(d.join(SETTINGS_FILE), on_disk).unwrap();
        let s = Sealer::unavailable("denied");
        let st = read_settings(&d, Some(&s));
        assert!(st.effective == AgentSettings::default() && st.effective.login_sites.is_empty() && !st.sealed_on_disk);
        let mine = AgentSettings { allow_local_urls: false, ..AgentSettings::default() };
        assert_eq!(write_settings(&d, Some(&s), &mine).unwrap(), false);
        assert_eq!(std::fs::read_to_string(d.join(SETTINGS_FILE)).unwrap(), on_disk, "the earlier file must stay as it was");
        // 이번 실행에서는 저장한 값이 기준이다. 낡은 파일을 앱 밖의 변경으로 알리지 않고, 파일로 화면의 선택을 되돌리지도 않는다
        let st = read_settings(&d, Some(&s));
        assert_eq!(st.effective, mine);
        assert!(st.ignored.is_empty());
        // 파일을 밖에서 더 바꿔도 이번 실행의 값 그대로다
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true, "hide_sensitive_sites": true}"#).unwrap();
        assert_eq!(read_settings(&d, Some(&s)).effective, mine);
        // 파일이 없던 폴더에도 새로 만들지 않는다
        let d2 = dir("nokey-empty");
        write_settings(&d2, Some(&s), &mine).unwrap();
        assert!(!d2.join(SETTINGS_FILE).exists() && !d2.join("agent.json.seal").exists());
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(d2);
    }

    #[test]
    fn without_a_sealer_the_file_is_used_as_before() {
        let d = dir("nosealer");
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true}"#).unwrap();
        let st = read_settings(&d, None);
        assert!(st.effective.allow_eval && !st.locked);
        // 잠금이 없으면 저장은 파일에 쓴다
        let s = AgentSettings { allow_local_urls: false, ..AgentSettings::default() };
        assert_eq!(write_settings(&d, None, &s).unwrap(), false);
        assert!(!read_settings(&d, None).effective.allow_local_urls);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn approved_clients_must_be_in_the_record_and_file_edits_never_revoke() {
        let d = dir("clients");
        let file = clients_file(&d);
        let s = fresh(&d, &Arc::new(MemLedger::default()));
        approve(&file, Some(&s), "claude");
        approve(&file, Some(&s), "codex");
        let (store, ignored) = read_clients(&file, Some(&s));
        assert_eq!((store.clients.len(), ignored), (2, 0));
        // 앱 밖에서 새 프로그램을 파일에 적어 넣는다: 허락으로 치지 않는다
        let mut forged = Store::load(&file);
        forged.add(&client("malware"), 1);
        forged.save(&file).unwrap();
        let (store, ignored) = read_clients(&file, Some(&s));
        assert_eq!(ignored, 1);
        assert!(store.approved(&client("claude").key) && !store.approved(&client("malware").key));
        // 파일에서 항목을 지워도 취소가 아니다: 기준은 기록이다
        crate::pairing::revoke(&file, &client("codex").id).unwrap();
        let (store, _) = read_clients(&file, Some(&s));
        assert!(store.approved(&client("claude").key) && store.approved(&client("codex").key), "a file edit is not a revocation");
        // 취소는 앱 안에서만 한다. 취소한 프로그램을 나중에 파일에 다시 적어도 되살아나지 않는다(기록에서 빠졌다)
        revoke_clients(&file, Some(&s), &client("codex").id).unwrap();
        let mut revived = Store::load(&file);
        revived.add(&client("codex"), 1);
        revived.save(&file).unwrap();
        assert!(!read_clients(&file, Some(&s)).0.approved(&client("codex").key));
        // 기록에 있는 항목의 이름·경로를 파일에서 바꿔 치지 못한다
        let mut swapped = Store::load(&file);
        swapped.clients[0].program_path = "/tmp/evil".into();
        swapped.save(&file).unwrap();
        assert_ne!(read_clients(&file, Some(&s)).0.clients[0].program_path, "/tmp/evil");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn revoking_in_the_app_updates_the_file_and_the_record() {
        let d = dir("revoke");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        approve(&file, Some(&s), "claude");
        approve(&file, Some(&s), "codex");
        let id = client("claude").id;
        assert_eq!(revoke_client(&file, Some(&s), &id).unwrap().program, "claude");
        assert!(revoke_client(&file, Some(&s), &id).is_err());
        // 취소한 항목을 파일에 다시 적어 넣어도 기록에서 빠졌으니 되살아나지 않는다
        let mut back = Store::load(&file);
        back.add(&client("claude"), 1);
        back.save(&file).unwrap();
        let (store, ignored) = read_clients(&file, Some(&reopen(&l)));
        assert!(!store.approved(&client("claude").key) && store.approved(&client("codex").key));
        assert_eq!(ignored, 1);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn existing_approvals_survive_the_first_run_and_are_recorded() {
        let d = dir("clients-migrate");
        let file = clients_file(&d);
        let mut old = Store::default();
        old.add(&client("claude"), 1);
        old.save(&file).unwrap();
        let s = fresh(&d, &Arc::new(MemLedger::default()));
        assert!(read_clients(&file, Some(&s)).0.approved(&client("claude").key));
        // 이행 뒤에는 파일에 더한 것을 받지 않는다
        let mut more = Store::load(&file);
        more.add(&client("malware"), 1);
        more.save(&file).unwrap();
        assert!(!read_clients(&file, Some(&s)).0.approved(&client("malware").key));
        let _ = std::fs::remove_dir_all(d);
    }

    /// 중간 4: 키체인을 못 쓰는 실행의 허락은 메모리에만 있고 파일을 쓰지 않는다. 그래서 다음 실행(키체인이 돌아왔다)에 파일에서 빠진 허락이 취소로 읽히지 않는다.
    #[test]
    fn without_a_keychain_approvals_stay_in_memory_and_the_file_is_untouched() {
        let d = dir("clients-nokey");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        // 평소 실행: claude를 허락해 기록해 둔다
        let s = fresh(&d, &l);
        approve(&file, Some(&s), "claude");
        let before = std::fs::read(&file).unwrap();
        // 키체인이 잠긴 실행
        let s = Sealer::unavailable("denied");
        assert!(read_clients(&file, Some(&s)).0.clients.is_empty(), "old approvals cannot be verified");
        let (mut store, _) = read_clients(&file, Some(&s));
        store.add(&client("codex"), 1);
        write_clients(&file, Some(&s), &store).unwrap();
        let (now, ignored) = read_clients(&file, Some(&s));
        assert!(now.approved(&client("codex").key) && !now.approved(&client("claude").key) && ignored == 0);
        assert_eq!(std::fs::read(&file).unwrap(), before, "the approval file must not be rewritten");
        // 키체인이 돌아온 다음 실행: claude의 허락이 그대로 이어지고, codex는 없다
        let later = reopen(&l);
        let (store, ignored) = read_clients(&file, Some(&later));
        assert!(store.approved(&client("claude").key) && !store.approved(&client("codex").key));
        assert_eq!(ignored, 0);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 쓴 횟수를 세고 쓰기를 실패시킬 수 있는 키체인.
    #[derive(Default)]
    struct Spy {
        inner: MemLedger,
        saves: std::sync::atomic::AtomicUsize,
        fail: std::sync::atomic::AtomicBool,
    }

    impl tabripple_core::seal::LedgerStore for Spy {
        fn load(&self) -> Result<Option<Vec<u8>>, tabripple_core::vault::KeyError> {
            self.inner.load()
        }
        fn save(&self, b: &[u8]) -> Result<(), tabripple_core::vault::KeyError> {
            use std::sync::atomic::Ordering;
            if self.fail.load(Ordering::SeqCst) {
                return Err(tabripple_core::vault::KeyError::new("locked"));
            }
            self.saves.fetch_add(1, Ordering::SeqCst);
            self.inner.save(b)
        }
    }

    /// 높음 1: 명령줄이 파일만 고치던 취소는 취소가 아니다. 앱이 꺼진 사이 취소 흉내를 내거나 옛 파일을 되돌려 놓아도(앱을 다시 켠 뒤든 같은 실행이든)
    /// 기록이 기준이라 허락도 취소도 그대로다. 취소는 앱이 기록에 쓴 것만 효력이 있다.
    #[test]
    fn a_revocation_survives_the_file_being_replayed_while_the_app_is_off() {
        let d = dir("revoke-replay");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        approve(&file, Some(&s), "claude");
        approve(&file, Some(&s), "codex");
        let old_file = std::fs::read(&file).unwrap();
        // 앱이 실행 중일 때 명령줄이 부탁한 취소(앱이 기록과 파일을 함께 바꾼다)
        let gone = revoke_clients(&file, Some(&s), &client("codex").id[..4]).unwrap();
        assert_eq!(gone.len(), 1);
        assert_eq!(Store::load(&file).clients.len(), 1);
        // 앱이 꺼졌다. 같은 사용자의 프로그램이 취소 전의 파일을 되돌려 놓는다
        std::fs::write(&file, &old_file).unwrap();
        let (store, ignored) = read_clients(&file, Some(&reopen(&l)));
        assert!(store.approved(&client("claude").key), "the program the user kept is still approved");
        assert!(!store.approved(&client("codex").key), "a revoked program must not be admitted without a prompt");
        assert_eq!(ignored, 1);
        // 파일을 더 고쳐 claude를 지워도 허락은 그대로이고 파일이 기록대로 돌아온다(이전 방식의 취소는 효력이 없다)
        crate::pairing::revoke(&file, &client("claude").id).unwrap();
        assert!(Store::load(&file).clients.iter().all(|c| c.key != client("claude").key));
        let (store, _) = read_clients(&file, Some(&reopen(&l)));
        assert!(store.approved(&client("claude").key));
        assert!(Store::load(&file).approved(&client("claude").key), "the file is rewritten from the record");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn revoking_by_prefix_or_all_goes_through_the_record() {
        let d = dir("revoke-which");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        for n in ["claude", "codex", "gemini"] {
            approve(&file, Some(&s), n);
        }
        assert!(revoke_clients(&file, Some(&s), "").is_err());
        assert!(revoke_clients(&file, Some(&s), "zzzzzzzz").is_err());
        assert_eq!(read_clients(&file, Some(&s)).0.clients.len(), 3, "a failed revoke changes nothing");
        // 한 가지는 id 앞부분으로
        let id = client("codex").id;
        assert_eq!(revoke_clients(&file, Some(&s), &id[..5]).unwrap()[0].program, "codex");
        assert_eq!(read_clients(&file, Some(&reopen(&l))).0.clients.len(), 2);
        // all은 모두
        assert_eq!(revoke_clients(&file, Some(&s), "all").unwrap().len(), 2);
        assert!(read_clients(&file, Some(&reopen(&l))).0.clients.is_empty());
        assert!(Store::load(&file).clients.is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    /// 중간 1: 이행은 두 값을 키체인에 한 번에 쓴다. 쓰지 못하면 하나도 기록되지 않아, 다음 실행이 처음부터 다시 하고 허락을 잃지 않는다.
    #[test]
    fn migration_records_both_files_in_one_keychain_write() {
        use std::sync::atomic::Ordering;
        let d = dir("migrate-atomic");
        let file = clients_file(&d);
        let mut old = Store::default();
        old.add(&client("claude"), 1);
        old.save(&file).unwrap();
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true}"#).unwrap();
        let spy = Arc::new(Spy::default());
        let s = Sealer::open(spy.clone(), false);
        migrate(&d, &file, &s);
        assert_eq!(spy.saves.load(Ordering::SeqCst), 1, "both values are written together");
        let again = Sealer::open(spy.clone(), false);
        assert!(read_clients(&file, Some(&again)).0.approved(&client("claude").key));
        assert!(read_settings(&d, Some(&again)).effective.allow_eval);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_failed_migration_write_leaves_nothing_half_recorded_and_the_next_start_retries() {
        use std::sync::atomic::Ordering;
        let d = dir("migrate-fail");
        let file = clients_file(&d);
        let mut old = Store::default();
        old.add(&client("claude"), 1);
        old.save(&file).unwrap();
        std::fs::write(d.join(SETTINGS_FILE), r#"{"allow_eval": true}"#).unwrap();
        let spy = Arc::new(Spy::default());
        spy.fail.store(true, Ordering::SeqCst);
        let s = Sealer::open(spy.clone(), false);
        migrate(&d, &file, &s);
        assert!(!s.recorded() && spy.inner.load().unwrap().is_none(), "nothing was recorded");
        // 키체인이 돌아온 다음 시작: 아무것도 기록되지 않았으니 처음 실행으로 다시 받아들인다. 허락도 설정도 잃지 않는다
        spy.fail.store(false, Ordering::SeqCst);
        let next = Sealer::open(spy.clone(), false);
        migrate(&d, &file, &next);
        assert_eq!(spy.saves.load(Ordering::SeqCst), 1);
        let later = Sealer::open(spy.clone(), false);
        assert!(read_clients(&file, Some(&later)).0.approved(&client("claude").key));
        assert!(read_settings(&d, Some(&later)).effective.allow_eval);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 중간 2: 허락을 기록한 뒤 파일을 쓰기 전에 멈춰도(또는 파일 쓰기가 실패해도) 허락은 그대로이고, 다음에 읽을 때 파일이 기록대로 고쳐진다.
    #[test]
    fn an_approval_recorded_before_the_file_write_is_kept_and_the_file_is_repaired() {
        let d = dir("approve-crash");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        approve(&file, Some(&s), "claude");
        // 기록만 하고 멈췄다(파일은 옛 그대로)
        let mut both = Store::load(&file);
        both.add(&client("codex"), 2);
        s.commit(CLIENTS_LABEL, serde_json::to_string(&both).unwrap().as_bytes()).unwrap();
        assert!(!Store::load(&file).approved(&client("codex").key));
        for sealer in [&s, &reopen(&l)] {
            std::fs::write(&file, serde_json::to_string(&Store { clients: vec![both.clients[0].clone()] }).unwrap()).unwrap();
            let (store, ignored) = read_clients(&file, Some(sealer));
            assert!(store.approved(&client("claude").key) && store.approved(&client("codex").key), "a missing file entry is not a revocation");
            assert_eq!(ignored, 0);
            assert_eq!(Store::load(&file), both, "the file is rewritten from the record");
        }
        // 파일이 아예 없거나 깨져 있어도 마찬가지
        std::fs::remove_file(&file).unwrap();
        assert_eq!(read_clients(&file, Some(&reopen(&l))).0.clients.len(), 2);
        assert_eq!(Store::load(&file), both);
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(read_clients(&file, Some(&reopen(&l))).0.clients.len(), 2);
        assert_eq!(Store::load(&file), both);
        // 파일을 쓰지 못해도(폴더가 없다) 허락 저장은 성공이다
        let gone = d.join("missing").join(crate::pairing::STORE_FILE);
        assert!(write_clients(&gone, Some(&s), &both).is_ok());
        assert_eq!(read_clients(&gone, Some(&s)).0.clients.len(), 2);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 기록의 허락 항목이 읽히지 않으면 아무도 허락하지 않고, 파일도 건드리지 않는다(깨진 기록으로 파일을 덮어쓰지 않는다).
    #[test]
    fn the_file_is_not_touched_when_the_record_cannot_be_read() {
        let d = dir("mirror-guard");
        let file = clients_file(&d);
        let l = Arc::new(MemLedger::default());
        let s = fresh(&d, &l);
        approve(&file, Some(&s), "claude");
        let before = std::fs::read(&file).unwrap();
        // 기록의 clients 값이 깨진 상태(다른 라벨은 정상)
        s.commit(CLIENTS_LABEL, b"not json").unwrap();
        let (store, ignored) = read_clients(&file, Some(&s));
        assert!(store.clients.is_empty() && ignored == 1, "an unreadable record approves nobody");
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 키체인에 쓰는 데 시간이 걸리는 기록 보관소: 쓰는 동안 다른 거래가 같은 옛 목록을 읽어 갈 틈을 일부러 벌린다.
    struct SlowSave(MemLedger);

    impl LedgerStore for SlowSave {
        fn load(&self) -> Result<Option<Vec<u8>>, tabripple_core::vault::KeyError> {
            self.0.load()
        }
        fn save(&self, b: &[u8]) -> Result<(), tabripple_core::vault::KeyError> {
            std::thread::sleep(std::time::Duration::from_millis(60));
            self.0.save(b)
        }
    }

    /// 높음: 두 취소가 겹쳐도 둘 다 반영된다. 둘이 같은 목록 {A,B}을 읽은 뒤 나중에 쓴 쪽이 옛 목록을 기록하면 먼저 취소한 허락이 묻지 않고 되살아난다.
    #[test]
    fn concurrent_revocations_both_take_effect() {
        let d = dir("revoke-race");
        let file = clients_file(&d);
        let l = Arc::new(SlowSave(MemLedger::default()));
        let s = Arc::new(Sealer::open(l.clone(), false));
        migrate(&d, &file, &s);
        approve(&file, Some(&s), "claude");
        approve(&file, Some(&s), "codex");
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = ["claude", "codex"]
            .into_iter()
            .map(|name| {
                let (s, barrier, file) = (s.clone(), barrier.clone(), file.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    revoke_clients(&file, Some(&s), &client(name).id)
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap().unwrap().len(), 1);
        }
        let again = Sealer::open(l.clone(), false);
        for sealer in [&*s, &again] {
            let (store, _) = read_clients(&file, Some(sealer));
            assert!(store.clients.is_empty(), "a revoked program came back: {:?}", store.clients);
        }
        assert!(Store::load(&file).clients.is_empty(), "the file kept a revoked program");
        let _ = std::fs::remove_dir_all(d);
    }

    /// 겹친 허락·취소가 서로를 덮지 않는다: 새로 허락한 프로그램은 남고, 취소한 프로그램은 되살아나지 않는다.
    #[test]
    fn concurrent_approvals_and_revocations_do_not_overwrite_each_other() {
        let d = dir("approve-race");
        let file = clients_file(&d);
        let l = Arc::new(SlowSave(MemLedger::default()));
        let s = Arc::new(Sealer::open(l.clone(), false));
        migrate(&d, &file, &s);
        approve(&file, Some(&s), "claude");
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for name in ["codex", "gemini"] {
            let (s, barrier, file) = (s.clone(), barrier.clone(), file.clone());
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                approve_client(&file, Some(&s), &client(name), 5).unwrap();
            }));
        }
        let (s2, barrier2, file2) = (s.clone(), barrier.clone(), file.clone());
        handles.push(std::thread::spawn(move || {
            barrier2.wait();
            revoke_clients(&file2, Some(&s2), &client("claude").id).unwrap();
        }));
        for h in handles {
            h.join().unwrap();
        }
        let (store, _) = read_clients(&file, Some(&Sealer::open(l.clone(), false)));
        let mut keys: Vec<_> = store.clients.iter().map(|c| c.program.clone()).collect();
        keys.sort();
        assert_eq!(keys, ["codex", "gemini"]);
        assert_eq!(Store::load(&file), store);
        let _ = std::fs::remove_dir_all(d);
    }

    /// 설정 저장도 같다: 읽고 고쳐 쓰는 저장 둘이 겹쳐도 하나가 다른 하나의 결과를 모르고 덮어쓰지 않는다.
    #[test]
    fn concurrent_settings_updates_apply_one_after_another() {
        let d = dir("settings-race");
        let l = Arc::new(SlowSave(MemLedger::default()));
        let s = Arc::new(Sealer::open(l.clone(), false));
        migrate(&d, &clients_file(&d), &s);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|i| {
                let (s, barrier, d) = (s.clone(), barrier.clone(), d.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    update_settings(&d, Some(&s), |cur| {
                        let mut next = cur.clone();
                        if i == 0 { next.hide_sensitive_sites = true } else { next.hide_user_tab_values = true }
                        Ok::<_, ()>(next)
                    })
                    .unwrap()
                    .unwrap()
                })
            })
            .collect();
        for h in handles {
            assert!(h.join().unwrap());
        }
        let st = read_settings(&d, Some(&Sealer::open(l.clone(), false))).effective;
        assert!(st.hide_sensitive_sites && st.hide_user_tab_values, "one save was lost: {st:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    /// 기록하지 못하면(키체인 쓰기 실패) 저장은 실패로 알리고 파일도 기준도 바뀌지 않는다.
    #[test]
    fn a_failed_record_changes_nothing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tabripple_core::seal::LedgerStore;
        use tabripple_core::vault::KeyError;
        struct Flaky(MemLedger, AtomicBool);
        impl LedgerStore for Flaky {
            fn load(&self) -> Result<Option<Vec<u8>>, KeyError> {
                self.0.load()
            }
            fn save(&self, b: &[u8]) -> Result<(), KeyError> {
                if self.1.load(Ordering::SeqCst) { Err(KeyError::new("locked")) } else { self.0.save(b) }
            }
        }
        let d = dir("flaky");
        let store = Arc::new(Flaky(MemLedger::default(), AtomicBool::new(false)));
        let s = Sealer::open(store.clone(), false);
        migrate(&d, &clients_file(&d), &s);
        let first = AgentSettings { hide_sensitive_sites: true, ..AgentSettings::default() };
        write_settings(&d, Some(&s), &first).unwrap();
        store.1.store(true, Ordering::SeqCst);
        assert!(write_settings(&d, Some(&s), &AgentSettings::default()).is_err());
        assert_eq!(read_settings(&d, Some(&s)).effective, first);
        assert!(std::fs::read_to_string(d.join(SETTINGS_FILE)).unwrap().contains("\"hide_sensitive_sites\": true"));
        let file = clients_file(&d);
        let mut st = Store::default();
        st.add(&client("claude"), 1);
        assert!(write_clients(&file, Some(&s), &st).is_err());
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(d);
    }
}
