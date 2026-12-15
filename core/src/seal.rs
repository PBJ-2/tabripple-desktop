//! 설정 잠금: 앱 밖의 프로그램이 설정 파일을 몰래 고쳐 보호를 풀지 못하게 하는 기준 기록.
//!
//! 에이전트 설정(`agent.json`)과 허락한 프로그램 목록(`agent-clients.json`)은 사용자가 읽을 수 있는 평문 파일이라, 같은 사용자로 도는 프로그램이 고치거나
//! 지우거나 옛 내용으로 되돌릴 수 있다. 그래서 "사용자가 마지막으로 정한 값"(기준)은 파일이 아니라 macOS 키체인 항목 하나(`keychain::MacLedger`)에 둔다.
//! 이 항목은 만든 앱만 묻지 않고 읽고 쓸 수 있고, 다른 프로그램은 사용자 허락 창을 거쳐야 한다. 앱이 설정 화면에서 저장하거나 새 프로그램을 허락할 때마다
//! 라벨(파일마다 하나)별 값 전체(`payload`)를 이 기록에 덮어쓴다. 기록은 시작할 때 한 번 읽어 메모리에 두고, 쓸 때마다 키체인에 함께 쓴다.
//!
//! 파일은 기준과 견주는 입력일 뿐이다. 기준이 디스크 파일이 아니므로
//! - 봉인 파일이나 `agent.json`을 지우고 `{}`를 써 넣어도 기준(기록)은 그대로라 좁혔던 설정이 기본값으로 풀리지 않고,
//! - 넓은 시절의 `agent.json`·`agent-clients.json`을 나중에 통째로 되돌려 놓아도(재생) 기준이 더 새 것이라 이긴다. 취소한 프로그램도 되살아나지 않는다.
//!
//! 처음 실행(`Baseline::Migrate`)은 "기록이 아직 하나도 없고, 앱이 이 데이터 폴더에서 돈 적이 없다"일 때만이다. 앱이 돈 적이 있는지는 부르는 쪽이
//! 암호화 금고 안의 표식으로 알려 준다(`open`의 `prior_run`): 키체인 항목만 지워서 처음 실행처럼 보이게 만들 수 없다.
//! - 기록이 있고 그 라벨의 값이 없다 / 기록이 깨졌다 / 기록이 사라졌는데 앱이 돈 적이 있다: 기준이 없다(`Untrusted`). 기본값만 믿는다.
//! - 키체인을 읽지 못한다(거부·잠김): 새로 만들지 않고 "쓸 수 없음"으로 둔다. 이번 실행에서 저장한 값만 메모리에 두고 믿으며, 디스크에도 키체인에도 쓰지 않는다
//!   (`commit`이 false). 부르는 쪽도 이때는 설정 파일을 쓰지 않는다.
use crate::vault::{KeyError, Vault};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 기록의 형식 번호.
const VERSION: u32 = 1;

/// 기록 하나(바이트)를 두는 곳. 제품은 키체인 항목, 시험은 메모리.
pub trait LedgerStore: Send + Sync {
    /// 저장한 기록을 읽는다. 기록이 없으면 `Ok(None)`. 있는데 읽지 못하면(거부·잠김) 오류: 없는 것으로 보고 새로 만들면 처음 실행으로 오인하게 된다.
    fn load(&self) -> Result<Option<Vec<u8>>, KeyError>;
    /// 기록을 통째로 덮어쓴다(없으면 만든다).
    fn save(&self, bytes: &[u8]) -> Result<(), KeyError>;
}

/// 메모리에만 두는 기록(시험, 시험 실행). 같은 `Arc`를 쓰는 `Sealer`끼리 "다시 켠 앱"처럼 기록을 이어 받는다.
#[derive(Default)]
pub struct MemLedger {
    slot: Mutex<Option<Vec<u8>>>,
}

impl LedgerStore for MemLedger {
    fn load(&self) -> Result<Option<Vec<u8>>, KeyError> {
        Ok(self.slot.lock().unwrap().clone())
    }
    fn save(&self, bytes: &[u8]) -> Result<(), KeyError> {
        *self.slot.lock().unwrap() = Some(bytes.to_vec());
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    v: u32,
    entries: BTreeMap<String, String>,
}

fn parse(bytes: &[u8]) -> Option<BTreeMap<String, String>> {
    let r: Record = serde_json::from_slice(bytes).ok()?;
    (r.v == VERSION).then_some(r.entries)
}

/// "앱이 이 데이터 폴더에서 돈 적이 있다" 표식 파일. 내용은 데이터 키로 암호화한다.
const MARKER_FILE: &str = "settings-lock.mark";
const MARKER_LABEL: &str = "settings-lock-marker";

/// 앱이 이 데이터 폴더에서 설정 잠금을 한 번이라도 켠 적이 있는가(표식 파일이 있다). `Sealer::open`의 `prior_run`으로 넘긴다.
/// 내용이 열리는지는 보지 않는다: 표식은 있으면 더 엄격해지기만 하므로 깨졌어도(데이터 키가 바뀌었어도) 돈 적이 있는 것으로 센다.
pub fn ran_before(data_dir: &Path) -> bool {
    std::fs::symlink_metadata(data_dir.join(MARKER_FILE)).is_ok()
}

/// 표식을 남긴다(금고 키가 없으면 암호화할 수 없어 남기지 않는다). 키체인 기록이 만들어진 뒤에 부른다.
pub fn mark_ran(vault: &Vault, data_dir: &Path) {
    if ran_before(data_dir) {
        return;
    }
    if let Err(e) = vault.write(&data_dir.join(MARKER_FILE), MARKER_LABEL, b"1") {
        crate::trace::log(format!("could not write the settings lock marker: {e}"));
    }
}

/// 파일의 바깥 변경을 판단할 기준.
#[derive(Debug, PartialEq, Eq)]
pub enum Baseline {
    /// 앱이 마지막으로 기록한(또는 키체인을 못 쓰는 실행에서 이번 실행에 저장한) 값.
    Sealed(Vec<u8>),
    /// 이 판의 첫 실행: 지금 파일을 받아들이고 기록한다.
    Migrate,
    /// 기준이 없다(기록이 깨졌거나 사라졌다, 키체인을 못 쓴다): 기본값만 믿는다.
    Untrusted,
}

pub struct Sealer {
    store: Option<Arc<dyn LedgerStore>>,
    why_not: Option<String>,
    fresh: AtomicBool,
    /// 키체인에 기록이 있다(읽었거나 이번 실행에서 썼다).
    recorded: AtomicBool,
    /// 기록의 내용(키체인 기록의 사본). 키체인이 없으면 이번 실행에서 저장한 값이다.
    entries: Mutex<BTreeMap<String, String>>,
    /// 같은 경고를 되풀이해 남기지 않는다.
    warned: Mutex<HashMap<String, String>>,
}

impl Sealer {
    /// 기록을 읽어 연다. `prior_run`은 앱이 이 데이터 폴더에서 이미 돈 적이 있다는 표식이다(금고 안에 있다):
    /// 키체인 기록이 없어도 돈 적이 있으면 처음 실행으로 보지 않는다. 읽지 못하면 쓸 수 없는 `Sealer`를 돌려주고 경고를 남긴다(이유만).
    pub fn open(store: Arc<dyn LedgerStore>, prior_run: bool) -> Sealer {
        match store.load() {
            Ok(None) => Sealer::with(Some(store), BTreeMap::new(), !prior_run, false),
            Ok(Some(bytes)) => match parse(&bytes) {
                Some(entries) => Sealer::with(Some(store), entries, false, true),
                None => {
                    crate::trace::log("WARNING: the settings record in the keychain is unreadable; the saved settings cannot be trusted");
                    eprintln!("tabripple: 경고: 키체인의 설정 잠금 기록이 손상되어 있어, 이전에 저장한 AI 설정과 허용한 프로그램 목록을 확인할 수 없습니다.");
                    Sealer::with(Some(store), BTreeMap::new(), false, true)
                }
            },
            Err(e) => {
                crate::trace::log(format!("WARNING: settings record unavailable: {e}; settings changes last only for this run"));
                eprintln!("tabripple: 경고: 키체인에서 설정 잠금 기록을 가져오지 못했습니다. 이번 실행에서 변경한 AI 설정과 허용한 프로그램 목록은 앱을 종료하면 사라질 수 있습니다.");
                Sealer::unavailable(e.to_string())
            }
        }
    }

    fn with(store: Option<Arc<dyn LedgerStore>>, entries: BTreeMap<String, String>, fresh: bool, recorded: bool) -> Sealer {
        Sealer { store, why_not: None, fresh: fresh.into(), recorded: recorded.into(), entries: Mutex::new(entries), warned: Mutex::default() }
    }

    pub fn unavailable(why: impl Into<String>) -> Sealer {
        Sealer { store: None, why_not: Some(why.into()), fresh: false.into(), recorded: false.into(), entries: Mutex::default(), warned: Mutex::default() }
    }

    /// 키체인에 기록을 남길 수 있다(기준이 디스크 밖에 있다).
    pub fn available(&self) -> bool {
        self.store.is_some()
    }

    /// 키체인 기록을 쓸 수 없는 이유(있을 때).
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.why_not.as_deref()
    }

    /// 키체인에 기록이 있다. 앱은 이때 "이 데이터 폴더에서 돈 적이 있다" 표식을 금고에 남긴다.
    pub fn recorded(&self) -> bool {
        self.recorded.load(Ordering::SeqCst)
    }

    /// 첫 실행의 이행을 마쳤다: 이제부터 값이 없으면 믿지 않는다.
    pub fn finish_migration(&self) {
        self.fresh.store(false, Ordering::SeqCst);
    }

    /// 값을 기록한다: 키체인에 쓰고(실패하면 오류, 기준은 그대로) 이번 실행의 기준으로 둔다. 키체인에 썼으면 true,
    /// 키체인을 못 쓰는 실행이라 메모리에만 두었으면 false(이때 부르는 쪽은 설정 파일도 쓰지 않는다). 기록과 같은 값이면 키체인을 다시 쓰지 않는다.
    pub fn commit(&self, label: &str, payload: &[u8]) -> io::Result<bool> {
        self.commit_many(&[(label, payload)])
    }

    /// 여러 값을 한 번에 기록한다: 키체인에는 한 번만 쓰므로 전부 기록되거나 하나도 기록되지 않는다(중간에서 멈춰도 일부만 남지 않는다).
    /// 반환값은 `commit`과 같다.
    pub fn commit_many(&self, items: &[(&str, &[u8])]) -> io::Result<bool> {
        let mut texts: Vec<(&str, &str)> = Vec::with_capacity(items.len());
        for (label, payload) in items {
            texts.push((label, std::str::from_utf8(payload).map_err(|_| io::Error::other("payload is not text"))?));
        }
        let mut entries = self.entries.lock().unwrap();
        let Some(store) = &self.store else {
            for (label, text) in texts {
                entries.insert(label.to_string(), text.to_string());
            }
            return Ok(false);
        };
        if texts.iter().all(|(label, text)| entries.get(*label).is_some_and(|p| p == text)) {
            return Ok(true);
        }
        let mut next = entries.clone();
        for (label, text) in texts {
            next.insert(label.to_string(), text.to_string());
        }
        let bytes = serde_json::to_vec(&Record { v: VERSION, entries: next.clone() }).map_err(io::Error::other)?;
        store.save(&bytes).map_err(|e| io::Error::other(e.to_string()))?;
        *entries = next;
        self.recorded.store(true, Ordering::SeqCst);
        Ok(true)
    }

    /// 파일을 판단할 기준. 기록(키체인 사본)이 있으면 그 값, 없으면 처음 실행일 때만 `Migrate`다.
    pub fn baseline(&self, label: &str) -> Baseline {
        if let Some(p) = self.entries.lock().unwrap().get(label) {
            return Baseline::Sealed(p.clone().into_bytes());
        }
        if self.store.is_some() && self.fresh.load(Ordering::SeqCst) { Baseline::Migrate } else { Baseline::Untrusted }
    }

    /// 경고를 한 번만 남긴다: 같은 이름(`topic`)에 같은 내용(`detail`)이면 다시 남기지 않는다. 주소나 값은 넣지 않는다(항목 이름만).
    pub fn warn_once(&self, topic: &str, detail: &str) {
        let mut w = self.warned.lock().unwrap();
        if w.get(topic).is_some_and(|d| d == detail) {
            return;
        }
        w.insert(topic.to_string(), detail.to_string());
        crate::trace::log(format!("WARNING: {topic}: {detail}"));
        eprintln!("tabripple: 경고: {topic}: {detail}");
    }
}

impl Sealer {
    /// 이 주제의 문제가 풀렸다: 같은 문제가 다시 생기면 경고를 다시 남긴다.
    pub fn settle(&self, topic: &str) {
        self.warned.lock().unwrap().remove(topic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// 읽기·쓰기 실패와 쓴 횟수를 고를 수 있는 기록 보관소.
    #[derive(Default)]
    struct Fake {
        data: Mutex<Option<Vec<u8>>>,
        fail_load: AtomicBool,
        fail_save: AtomicBool,
        saves: AtomicUsize,
    }

    impl LedgerStore for Fake {
        fn load(&self) -> Result<Option<Vec<u8>>, KeyError> {
            if self.fail_load.load(Ordering::SeqCst) {
                return Err(KeyError::new("denied"));
            }
            Ok(self.data.lock().unwrap().clone())
        }
        fn save(&self, bytes: &[u8]) -> Result<(), KeyError> {
            if self.fail_save.load(Ordering::SeqCst) {
                return Err(KeyError::new("locked"));
            }
            self.saves.fetch_add(1, Ordering::SeqCst);
            *self.data.lock().unwrap() = Some(bytes.to_vec());
            Ok(())
        }
    }

    fn open(f: &Arc<Fake>, prior_run: bool) -> Sealer {
        Sealer::open(f.clone(), prior_run)
    }

    #[test]
    fn a_committed_value_survives_a_restart_and_the_first_run_happens_once() {
        let f = Arc::new(Fake::default());
        // 기록도 표식도 없다: 이 판의 첫 실행
        let s = open(&f, false);
        assert!(s.available() && !s.recorded());
        assert_eq!(s.baseline("a"), Baseline::Migrate);
        assert_eq!(s.commit("a", br#"{"allow_eval":false}"#).unwrap(), true);
        assert_eq!(s.baseline("b"), Baseline::Migrate, "the other label is still waiting for its migration");
        s.commit("b", b"[]").unwrap();
        s.finish_migration();
        assert!(s.recorded());
        assert_eq!(s.baseline("a"), Baseline::Sealed(br#"{"allow_eval":false}"#.to_vec()));
        // 다시 켠 앱: 같은 기록을 이어 받고 처음 실행으로 오인하지 않는다
        let later = open(&f, false);
        assert!(later.recorded());
        assert_eq!(later.baseline("a"), Baseline::Sealed(br#"{"allow_eval":false}"#.to_vec()));
        assert_eq!(later.baseline("b"), Baseline::Sealed(b"[]".to_vec()));
        // 새 라벨은 기록에 없으니 믿지 않는다(이행을 마쳤다)
        assert_eq!(later.baseline("c"), Baseline::Untrusted);
    }

    #[test]
    fn a_vanished_record_is_not_a_first_run_when_the_app_has_run_here_before() {
        let f = Arc::new(Fake::default());
        // 키체인 기록이 사라졌지만 금고의 표식이 돈 적이 있다고 알린다
        let s = open(&f, true);
        assert_eq!(s.baseline("a"), Baseline::Untrusted);
        // 이 실행에서 저장하면 그때부터는 그 값이 기준이다
        assert_eq!(s.commit("a", b"{}").unwrap(), true);
        assert_eq!(open(&f, true).baseline("a"), Baseline::Sealed(b"{}".to_vec()));
        // 기록이 있으면 표식이 없어도(금고 파일을 지워도) 기록이 이긴다: 처음 실행이 되지 않는다
        assert_eq!(open(&f, false).baseline("zz"), Baseline::Untrusted);
    }

    #[test]
    fn a_broken_record_is_never_taken_for_a_first_run() {
        let f = Arc::new(Fake::default());
        for junk in [&b"not json"[..], br#"{"v":9,"entries":{}}"#, br#"{"entries":{}}"#] {
            *f.data.lock().unwrap() = Some(junk.to_vec());
            let s = open(&f, false);
            assert!(s.available() && s.recorded());
            assert_eq!(s.baseline("a"), Baseline::Untrusted, "{}", String::from_utf8_lossy(junk));
        }
        // 저장하면 새 기록으로 바로잡힌다
        let s = open(&f, false);
        s.commit("a", b"{}").unwrap();
        assert_eq!(open(&f, false).baseline("a"), Baseline::Sealed(b"{}".to_vec()));
    }

    #[test]
    fn an_unreadable_keychain_is_never_a_first_run_and_nothing_is_written() {
        let f = Arc::new(Fake::default());
        f.fail_load.store(true, Ordering::SeqCst);
        let s = open(&f, false);
        assert!(!s.available() && s.unavailable_reason().is_some() && !s.recorded());
        assert_eq!(s.baseline("a"), Baseline::Untrusted);
        // 이번 실행에서 저장한 값만 믿고, 키체인에는 쓰지 않는다
        assert_eq!(s.commit("a", b"{\"k\":1}").unwrap(), false);
        assert_eq!(s.baseline("a"), Baseline::Sealed(b"{\"k\":1}".to_vec()));
        assert_eq!(f.saves.load(Ordering::SeqCst), 0);
        s.finish_migration();
        assert_eq!(s.baseline("b"), Baseline::Untrusted);
        assert!(Sealer::unavailable("x").unavailable_reason() == Some("x"));
    }

    #[test]
    fn a_failed_write_keeps_the_old_baseline() {
        let f = Arc::new(Fake::default());
        let s = open(&f, false);
        s.commit("a", b"1").unwrap();
        f.fail_save.store(true, Ordering::SeqCst);
        assert!(s.commit("a", b"2").is_err());
        assert_eq!(s.baseline("a"), Baseline::Sealed(b"1".to_vec()), "a value that was not recorded must not become the baseline");
        f.fail_save.store(false, Ordering::SeqCst);
        s.commit("a", b"2").unwrap();
        assert_eq!(open(&f, false).baseline("a"), Baseline::Sealed(b"2".to_vec()));
    }

    /// 여러 값은 키체인에 한 번 쓴다: 쓰기가 실패하면 하나도 바뀌지 않고, 성공하면 모두 함께 이어진다.
    #[test]
    fn several_values_are_recorded_in_one_keychain_write() {
        let f = Arc::new(Fake::default());
        let s = open(&f, false);
        assert_eq!(s.commit_many(&[("a", b"1"), ("b", b"2")]).unwrap(), true);
        assert_eq!(f.saves.load(Ordering::SeqCst), 1, "one write for both values");
        let later = open(&f, false);
        assert_eq!((later.baseline("a"), later.baseline("b")), (Baseline::Sealed(b"1".to_vec()), Baseline::Sealed(b"2".to_vec())));
        // 같은 값이면 쓰지 않고, 하나라도 다르면 한 번 쓴다
        s.commit_many(&[("a", b"1"), ("b", b"2")]).unwrap();
        assert_eq!(f.saves.load(Ordering::SeqCst), 1);
        s.commit_many(&[("a", b"1"), ("b", b"3")]).unwrap();
        assert_eq!(f.saves.load(Ordering::SeqCst), 2);
        // 쓰기가 실패하면 어느 쪽도 바뀌지 않는다
        f.fail_save.store(true, Ordering::SeqCst);
        assert!(s.commit_many(&[("a", b"9"), ("b", b"9")]).is_err());
        assert_eq!((s.baseline("a"), s.baseline("b")), (Baseline::Sealed(b"1".to_vec()), Baseline::Sealed(b"3".to_vec())));
        assert_eq!((open(&f, false).baseline("a"), open(&f, false).baseline("b")), (Baseline::Sealed(b"1".to_vec()), Baseline::Sealed(b"3".to_vec())));
        // 키체인을 못 쓰는 실행은 메모리에만 둔다
        let un = Sealer::unavailable("denied");
        assert_eq!(un.commit_many(&[("a", b"1"), ("b", b"2")]).unwrap(), false);
        assert_eq!((un.baseline("a"), un.baseline("b")), (Baseline::Sealed(b"1".to_vec()), Baseline::Sealed(b"2".to_vec())));
    }

    #[test]
    fn writing_the_same_value_again_does_not_touch_the_keychain() {
        let f = Arc::new(Fake::default());
        let s = open(&f, false);
        s.commit("a", b"1").unwrap();
        s.commit("a", b"1").unwrap();
        assert_eq!(f.saves.load(Ordering::SeqCst), 1);
        s.commit("a", b"2").unwrap();
        assert_eq!(f.saves.load(Ordering::SeqCst), 2);
        assert!(s.commit("a", &[0xff, 0xfe]).is_err(), "only text payloads are recorded");
    }

    #[test]
    fn the_marker_is_written_once_encrypted_and_only_with_a_vault_key() {
        let dir = crate::vault::tests::temp_dir("seal-marker");
        assert!(!ran_before(&dir));
        // 금고 키가 없으면 남기지 않는다
        mark_ran(&Vault::memory_only(), &dir);
        assert!(!ran_before(&dir));
        let vault = Vault::with_key(&[3; crate::vault::KEY_LEN]);
        mark_ran(&vault, &dir);
        assert!(ran_before(&dir));
        let bytes = std::fs::read(dir.join(MARKER_FILE)).unwrap();
        assert!(bytes.starts_with(b"TRV1"), "the marker is vault-encrypted");
        assert_eq!(vault.unseal(MARKER_LABEL, &bytes), crate::vault::Loaded::Opened(b"1".to_vec()));
        // 다시 불러도 그대로
        mark_ran(&vault, &dir);
        assert_eq!(std::fs::read(dir.join(MARKER_FILE)).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_memory_ledger_hands_its_record_to_the_next_sealer() {
        let m = Arc::new(MemLedger::default());
        let s = Sealer::open(m.clone(), false);
        s.commit("a", b"{}").unwrap();
        assert_eq!(Sealer::open(m, false).baseline("a"), Baseline::Sealed(b"{}".to_vec()));
    }
}
