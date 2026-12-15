//! 확장의 네이티브 메시징 호스트(`chrome.runtime.connectNative`) 등록 파일을 크롬 폴더에서 이 앱의 폴더로 복사한다.
//!
//! 왜: 은행·관공서의 키보드 보안 프로그램(TouchEn nxKey 등), iCloud 암호 확장, Google Drive 오프라인 같은 확장은 컴퓨터에 설치된 프로그램과
//! 네이티브 메시징으로 이야기한다. 프로그램 설치기는 등록 파일(`<호스트 이름>.json`)을 크롬의 폴더에만 둔다:
//! 시스템 `/Library/Google/Chrome/NativeMessagingHosts`, 사용자 `~/Library/Application Support/Google/Chrome/NativeMessagingHosts`.
//! 크로미움 이름으로 빌드한 이 앱은 `/Library/Application Support/Chromium/NativeMessagingHosts`와 데이터 폴더 아래 `NativeMessagingHosts`만 읽어서,
//! 확장이 프로그램을 찾지 못했다(은행 사이트가 "설치해 주세요"를 되풀이한다). 경로를 바꾸는 크로미움 스위치는 없다.
//!
//! 그래서 시작할 때마다(크로미움을 켜기 전) 크롬의 두 폴더에 있는 등록 파일을 데이터 폴더의 `NativeMessagingHosts`로 복사한다.
//! - 심볼릭 링크가 아니라 내용을 복사한다(원본이 링크여도 그 내용을). 내용(`allowed_origins`의 확장 id, 프로그램 경로)은 고치지 않는다.
//! - 같은 이름이 두 폴더에 다 있으면 크롬처럼 사용자 폴더의 것을 쓴다(크롬은 사용자 폴더를 먼저 찾는다).
//! - 이 앱이 복사한 파일은 이름과 내용의 해시를 기록(`.tabripple-copied`)해 둔다. 그 뒤 원본이 바뀌면 고쳐 쓰고, 원본이 없어지면(프로그램을 지웠다) 지운다.
//!   기록과 내용이 다르거나(사용자가 고쳤다) 기록에 없는 파일(원본과 내용이 같아도), 심볼릭 링크는 사용자의 것으로 보고 건드리지 않는다.
//!   이 앱이 실제로 쓴 파일만 기록한다: 기록을 잃으면 그 파일들도 사용자의 것으로 남는다. 다시 돌려도 바뀌는 것이 없다.
//!   파일을 쓰기 전에 기록부터 쓴다(바꾸기 전과 후의 해시를 함께): 파일을 바꾼 뒤 기록을 저장하기 전에 앱이 끝나도 다음에 두 해시 가운데 하나로 이 앱의 것임을 안다.
//! - 원본이 "없어졌다"는 것은 원본 폴더를 다 읽었고 그 파일이 없을 때(폴더나 파일이 없다, 링크가 끊어졌다)만이다.
//!   폴더나 파일을 읽지 못하면(권한, 일시적인 오류) 그 복사본은 지우지도 고쳐 쓰지도 않는다. 앞 폴더(사용자 폴더)를 읽지 못하면
//!   뒤 폴더(시스템 폴더)의 같은 이름으로도 고쳐 쓰지 않는다(앞 폴더의 것이 원본일 수 있다).
//! - 로그에는 개수만 남긴다(경로·호스트 이름은 남기지 않는다).
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 데이터 폴더 아래, 크로미움이 사용자 수준 호스트를 찾는 폴더(`chrome::DIR_USER_NATIVE_MESSAGING`).
pub const DEST_DIR: &str = "NativeMessagingHosts";
/// 이 앱이 복사한 파일의 기록(호스트 이름이 아니라서 크로미움이 읽지 않는다: `.json`으로 끝나지 않는다).
const RECORD: &str = ".tabripple-copied";
/// 등록 파일 크기 상한. 실제 파일은 1KB 안팎이다.
const MAX_MANIFEST: u64 = 64 * 1024;

/// 한 번 맞춘 결과(개수만).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    /// 새로 복사했다.
    pub copied: usize,
    /// 원본이 바뀌어 고쳐 썼다.
    pub updated: usize,
    /// 이미 같다.
    pub unchanged: usize,
    /// 원본이 없어져 이 앱이 복사했던 파일을 지웠다.
    pub removed: usize,
    /// 사용자가 두었거나 고친 파일이라 그대로 두었다.
    pub user_owned: usize,
    /// 읽거나 쓰지 못했다.
    pub failed: usize,
}

/// 크롬이 호스트를 찾는 폴더들. 먼저 나온 폴더의 것이 이긴다(크롬처럼 사용자 폴더가 먼저).
pub fn chrome_sources(home: &Path) -> Vec<PathBuf> {
    vec![home.join("Library/Application Support/Google/Chrome/NativeMessagingHosts"), PathBuf::from("/Library/Google/Chrome/NativeMessagingHosts")]
}

/// 시작할 때 부른다(크로미움을 켜기 전). `data_dir`는 이 앱의 데이터 폴더(`root_cache_path`).
pub fn sync(data_dir: &Path) {
    let Some(home) = std::env::var_os("HOME") else { return };
    let c = sync_dirs(&chrome_sources(Path::new(&home)), &data_dir.join(DEST_DIR));
    tabripple_core::trace::log(format!(
        "native messaging hosts: {} copied, {} updated, {} unchanged, {} removed, {} left as the user's, {} failed",
        c.copied, c.updated, c.unchanged, c.removed, c.user_owned, c.failed
    ));
}

/// 크로미움이 받는 호스트 이름인가(`NativeMessagingHostManifest::IsValidName`): 소문자·숫자·`_`·`.`이고, `.`으로 시작·끝나거나 `..`가 없다.
pub fn valid_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
}

/// 파일 이름이 등록 파일(`<호스트 이름>.json`)이면 그 이름.
fn manifest_name(file: &str) -> Option<&str> {
    file.strip_suffix(".json").filter(|stem| valid_host_name(stem))
}

/// 내용 해시(FNV-1a 64). 판이 바뀌어도 같은 값이어야 해서 표준 라이브러리의 해시(알고리즘이 정해져 있지 않다)를 쓰지 않는다.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// 원본 폴더들을 읽은 결과.
#[derive(Default)]
struct Sources {
    /// 등록 파일: 파일 이름 → 내용. 먼저 나온 폴더의 것이 이긴다.
    files: BTreeMap<String, Vec<u8>>,
    /// 있지만 읽지 못한(권한, 일시적인 오류) 이름. 없어진 것이 아니므로 그 이름의 복사본은 고쳐 쓰지도 지우지도 않고, 뒤 폴더의 같은 이름으로 바꾸지도 않는다.
    unsure: BTreeSet<String>,
    /// 폴더 하나를 읽지 못했다(없어서가 아니다): 어떤 이름이 있는지 모르므로 아무것도 지우지 않는다.
    incomplete: bool,
    /// 읽지 못한 폴더보다 뒤 폴더에서 읽은 이름. 앞 폴더(먼저 쓰는 폴더)에 같은 이름이 있을 수 있으므로 이 내용으로 이 앱의 복사본을 고쳐 쓰지 않는다.
    shadowed: BTreeSet<String>,
}

/// 원본 폴더들의 등록 파일을 읽는다. 링크는 따라가 내용을 읽는다. 없다고 확실한 것(`NotFound`: 폴더나 파일이 없다, 링크가 끊어졌다)만 없는 것으로 본다.
fn read_sources(sources: &[PathBuf], failed: &mut usize) -> Sources {
    let mut out = Sources::default();
    for dir in sources {
        // 앞 폴더 가운데 읽지 못한 것이 있다: 이 폴더에서 읽은 이름은 앞 폴더의 같은 이름에 가려졌을 수 있다
        let blind = out.incomplete;
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                out.incomplete = true;
                *failed += 1;
                continue;
            }
        };
        for e in entries {
            let Ok(e) = e else {
                out.incomplete = true;
                *failed += 1;
                continue;
            };
            let file = e.file_name().to_string_lossy().into_owned();
            if manifest_name(&file).is_none() || out.files.contains_key(&file) || out.unsure.contains(&file) {
                continue;
            }
            match std::fs::metadata(e.path()) {
                Ok(m) if m.is_file() && m.len() <= MAX_MANIFEST => match std::fs::read(e.path()) {
                    Ok(bytes) => {
                        if blind {
                            out.shadowed.insert(file.clone());
                        }
                        out.files.insert(file, bytes);
                    }
                    // 그 사이 지워졌다
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(_) => {
                        *failed += 1;
                        out.unsure.insert(file);
                    }
                },
                // 폴더이거나 너무 크다: 복사하지 않지만, 있기는 하므로 복사본을 지우지도 않는다
                Ok(_) => {
                    out.unsure.insert(file);
                }
                // 끊어진 링크 등: 없다
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(_) => {
                    *failed += 1;
                    out.unsure.insert(file);
                }
            }
        }
    }
    out
}

/// 기록: 파일 이름 → 이 앱이 쓴 내용으로 받아들이는 해시들. 보통 하나이고, 파일을 바꾸는 동안에는 바꾸기 전과 후 둘이다(먼저 기록하고 바꾼다:
/// 바꾼 뒤 기록을 저장하기 전에 앱이 끝나도 그 파일은 이 앱의 것으로 남는다). 줄마다 `이름\t해시[\t해시]`.
type Record = BTreeMap<String, Vec<u64>>;

fn read_record(dest: &Path) -> Record {
    let Ok(text) = std::fs::read_to_string(dest.join(RECORD)) else { return BTreeMap::new() };
    text.lines()
        .filter_map(|l| {
            let mut fields = l.split('\t');
            let name = fields.next()?;
            let hashes: Option<Vec<u64>> = fields.map(|h| u64::from_str_radix(h, 16).ok()).collect();
            Some((name.to_string(), hashes.filter(|h| !h.is_empty())?))
        })
        .filter(|(name, _)| manifest_name(name).is_some())
        .collect()
}

/// 임시 파일에 쓰고 이름을 바꾼다(크로미움이 반쯤 쓴 파일을 읽지 않게).
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no parent"))?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn save_record(dest: &Path, record: &Record) -> std::io::Result<()> {
    let path = dest.join(RECORD);
    if record.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let text: String = record
        .iter()
        .map(|(name, hashes)| {
            let hashes: Vec<String> = hashes.iter().map(|h| format!("{h:016x}")).collect();
            format!("{name}\t{}\n", hashes.join("\t"))
        })
        .collect();
    write_atomic(&path, text.as_bytes())
}

/// 지금 이 자리의 파일: 없다 / 사용자가 둔 링크다 / 내용.
enum Existing {
    Missing,
    Link,
    File(Vec<u8>),
    Unreadable,
}

fn existing(path: &Path) -> Existing {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Existing::Missing,
        Err(_) => Existing::Unreadable,
        Ok(m) if m.file_type().is_symlink() => Existing::Link,
        Ok(m) if !m.is_file() => Existing::Link,
        Ok(_) => std::fs::read(path).map_or(Existing::Unreadable, Existing::File),
    }
}

/// `sources`(크롬 폴더들)의 등록 파일을 `dest`에 맞춘다.
pub fn sync_dirs(sources: &[PathBuf], dest: &Path) -> Counts {
    let mut c = Counts::default();
    let Sources { files: wanted, unsure, incomplete, shadowed } = read_sources(sources, &mut c.failed);
    let mut record = read_record(dest);
    // 디스크에 있는 기록(마지막 저장 뒤에는 그 내용)
    let mut saved = record.clone();
    if !wanted.is_empty() && std::fs::create_dir_all(dest).is_err() {
        c.failed += wanted.len();
        return c;
    }
    // 쓸 것: (이름, 내용, 바꾸기 전 파일의 해시: 새로 복사하면 None)
    let mut writes: Vec<(&String, &Vec<u8>, Option<u64>)> = Vec::new();
    for (file, bytes) in &wanted {
        let path = dest.join(file);
        // 이 앱이 쓴 그대로인 파일인가: 기록에 있고 내용이 기록의 해시 가운데 하나와 같다. 내용이 원본과 같아도 기록에 없으면 이 앱이 쓴 것이 아니다
        // (사용자가 직접 복사해 두었을 수 있다): 그런 파일을 이 앱의 것으로 적으면 나중에 원본이 바뀌거나 없어질 때 고쳐 쓰거나 지우게 된다
        let ours = |current: &[u8]| record.get(file).is_some_and(|h| h.contains(&fnv(current)));
        match existing(&path) {
            Existing::Missing => writes.push((file, bytes, None)),
            Existing::File(current) if ours(&current) && current == *bytes => {
                record.insert(file.clone(), vec![fnv(bytes)]);
                c.unchanged += 1;
            }
            // 이 이름을 먼저 쓰는 앞 폴더를 읽지 못했다: 그 폴더의 같은 이름이 이 복사본의 원본일 수 있으므로 뒤 폴더의 것으로 고쳐 쓰지 않는다
            Existing::File(current) if ours(&current) && shadowed.contains(file) => {
                record.insert(file.clone(), vec![fnv(&current)]);
            }
            Existing::File(current) if ours(&current) => writes.push((file, bytes, Some(fnv(&current)))),
            Existing::File(_) | Existing::Link => {
                // 사용자가 두었거나 고쳤다(같은 내용이어도 이 앱이 쓴 것이 아니다): 손대지 않고, 앞으로도 이 앱의 것으로 보지 않는다
                record.remove(file);
                c.user_owned += 1;
            }
            Existing::Unreadable => c.failed += 1,
        }
    }
    // 파일을 바꾸기 전에 바꾸기 전과 후의 해시를 함께 기록해 둔다: 바꾼 뒤 기록을 저장하기 전에 앱이 끝나도(강제 종료, 전원) 그 파일이 이 앱의 것으로 남는다.
    // 기록을 먼저 쓰지 못하면 바꾸지 않는다(바꾼 파일이 기록에 없으면 다음부터 사용자의 것이 되어 원본이 바뀌어도 고쳐 쓰지 못한다)
    if !writes.is_empty() {
        let mut ahead = record.clone();
        for (file, bytes, old) in &writes {
            ahead.insert((*file).clone(), old.iter().copied().chain([fnv(bytes)]).collect());
        }
        match save_record(dest, &ahead) {
            Ok(()) => {
                record = ahead;
                saved = record.clone();
            }
            Err(_) => {
                c.failed += writes.len();
                writes.clear();
            }
        }
    }
    for (file, bytes, old) in writes {
        match write_atomic(&dest.join(file), bytes) {
            Ok(()) => {
                record.insert(file.clone(), vec![fnv(bytes)]);
                if old.is_some() {
                    c.updated += 1;
                } else {
                    c.copied += 1;
                }
            }
            // 바꾸지 못했다(이름 바꾸기로 쓰므로 파일은 그대로다): 기록도 바꾸기 전으로
            Err(_) => {
                match old {
                    Some(h) => record.insert(file.clone(), vec![h]),
                    None => record.remove(file),
                };
                c.failed += 1;
            }
        }
    }
    // 원본이 없어진 것: 이 앱이 복사한 그대로면 지운다. 원본 폴더를 다 읽었고 그 이름이 없다고 확실할 때만이다:
    // 읽지 못한 폴더나 파일(권한, 일시적인 오류)을 없어진 것으로 보면 멀쩡히 설치된 프로그램의 등록 파일을 지우게 된다
    let gone: Vec<(String, Vec<u64>)> = if incomplete {
        Vec::new()
    } else {
        record.iter().filter(|(f, _)| !wanted.contains_key(*f) && !unsure.contains(*f)).map(|(f, h)| (f.clone(), h.clone())).collect()
    };
    for (file, hashes) in gone {
        let path = dest.join(&file);
        match existing(&path) {
            Existing::Missing => {
                record.remove(&file);
            }
            Existing::File(current) if hashes.contains(&fnv(&current)) => match std::fs::remove_file(&path) {
                Ok(()) => {
                    record.remove(&file);
                    c.removed += 1;
                }
                Err(_) => c.failed += 1,
            },
            Existing::File(_) | Existing::Link => {
                record.remove(&file);
                c.user_owned += 1;
            }
            Existing::Unreadable => c.failed += 1,
        }
    }
    #[cfg(test)]
    if CRASH_BEFORE_FINAL_SAVE.with(|f| f.get()) {
        return c;
    }
    if record != saved && save_record(dest, &record).is_err() {
        c.failed += 1;
    }
    c
}

#[cfg(test)]
thread_local! {
    /// 시험용: 파일을 다 쓴 뒤 마지막 기록 저장 직전에 앱이 끝난 것처럼 멈춘다.
    static CRASH_BEFORE_FINAL_SAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tr-nativehosts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn read(dir: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.join(name)).ok()
    }

    #[test]
    fn host_names_follow_chromium_rules() {
        for ok in ["kr.co.raon.touchenex", "com.apple.passwordmanager", "com.notion.meeting_notes.v2", "a", "a_b.c9"] {
            assert!(valid_host_name(ok), "{ok}");
        }
        for bad in ["", ".a", "a.", "a..b", "Com.apple", "a-b", "a/b", "../x", "a b"] {
            assert!(!valid_host_name(bad), "{bad}");
        }
        assert_eq!(manifest_name("kr.co.raon.touchenex.json"), Some("kr.co.raon.touchenex"));
        assert_eq!(manifest_name(".tabripple-copied"), None);
        assert_eq!(manifest_name("readme.txt"), None);
        assert_eq!(manifest_name(".json"), None);
    }

    #[test]
    fn copies_manifests_as_is_and_a_second_run_changes_nothing() {
        let root = temp("copy");
        let (user, system, dest) = (root.join("user"), root.join("system"), root.join("dest"));
        put(&system, "kr.co.raon.touchenex.json", r#"{"name":"kr.co.raon.touchenex","allowed_origins":["chrome-extension://abc/"]}"#);
        put(&user, "com.google.drive.nativeproxy.json", r#"{"name":"com.google.drive.nativeproxy"}"#);
        put(&system, "not a host.json", "{}");
        put(&system, "notes.txt", "x");
        let c = sync_dirs(&[user.clone(), system.clone()], &dest);
        assert_eq!((c.copied, c.failed), (2, 0), "{c:?}");
        assert_eq!(read(&dest, "kr.co.raon.touchenex.json").unwrap(), read(&system, "kr.co.raon.touchenex.json").unwrap());
        assert!(read(&dest, "not a host.json").is_none() && read(&dest, "notes.txt").is_none());
        // 복사한 것은 링크가 아니라 파일이다
        assert!(std::fs::symlink_metadata(dest.join("kr.co.raon.touchenex.json")).unwrap().file_type().is_file());
        let again = sync_dirs(&[user, system], &dest);
        assert_eq!(again, Counts { unchanged: 2, ..Counts::default() });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_user_folder_wins_over_the_system_folder_like_chrome() {
        let root = temp("order");
        let (user, system, dest) = (root.join("user"), root.join("system"), root.join("dest"));
        put(&system, "com.example.host.json", "system");
        put(&user, "com.example.host.json", "user");
        sync_dirs(&[user, system], &dest);
        assert_eq!(read(&dest, "com.example.host.json").as_deref(), Some("user"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symlinked_sources_are_copied_by_content() {
        let root = temp("link");
        let (system, dest, real) = (root.join("system"), root.join("dest"), root.join("cryptex"));
        put(&real, "com.apple.passwordmanager.json", "apple");
        std::fs::create_dir_all(&system).unwrap();
        std::os::unix::fs::symlink(real.join("com.apple.passwordmanager.json"), system.join("com.apple.passwordmanager.json")).unwrap();
        // 끊어진 링크는 건너뛴다
        std::os::unix::fs::symlink(root.join("nowhere.json"), system.join("com.broken.link.json")).unwrap();
        let c = sync_dirs(&[system], &dest);
        assert_eq!((c.copied, c.failed), (1, 0), "{c:?}");
        let meta = std::fs::symlink_metadata(dest.join("com.apple.passwordmanager.json")).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(read(&dest, "com.apple.passwordmanager.json").as_deref(), Some("apple"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updates_and_removes_only_what_it_copied() {
        let root = temp("update");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        put(&src, "com.b.json", "b1");
        put(&src, "com.c.json", "c1");
        sync_dirs(std::slice::from_ref(&src), &dest);
        // 원본이 바뀌었다: 이 앱이 복사한 그대로인 것은 고쳐 쓴다
        put(&src, "com.a.json", "a2");
        // 사용자가 고친 것은 원본이 바뀌어도 그대로 둔다
        put(&dest, "com.b.json", "b-user");
        put(&src, "com.b.json", "b2");
        // 원본이 없어졌다(프로그램을 지웠다): 복사한 그대로인 것은 지운다
        std::fs::remove_file(src.join("com.c.json")).unwrap();
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(c, Counts { updated: 1, removed: 1, user_owned: 1, ..Counts::default() });
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a2"));
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b-user"));
        assert!(read(&dest, "com.c.json").is_none());
        // 사용자가 고친 파일은 원본이 없어져도 지우지 않는다
        std::fs::remove_file(src.join("com.b.json")).unwrap();
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(c.removed, 0, "{c:?}");
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b-user"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_the_user_put_there_are_never_replaced_or_removed() {
        let root = temp("user");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.mine.json", "chrome");
        put(&dest, "com.mine.json", "mine");
        put(&dest, "com.only.mine.json", "only");
        std::os::unix::fs::symlink(root.join("elsewhere.json"), dest.join("com.linked.json")).unwrap();
        put(&src, "com.linked.json", "chrome");
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(c, Counts { user_owned: 2, ..Counts::default() });
        assert_eq!(read(&dest, "com.mine.json").as_deref(), Some("mine"));
        assert_eq!(read(&dest, "com.only.mine.json").as_deref(), Some("only"));
        assert!(std::fs::symlink_metadata(dest.join("com.linked.json")).unwrap().file_type().is_symlink());
        // 원본을 지워도 사용자 파일은 남는다
        std::fs::remove_file(src.join("com.mine.json")).unwrap();
        sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(read(&dest, "com.mine.json").as_deref(), Some("mine"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_is_created_when_chrome_has_no_hosts() {
        let root = temp("empty");
        let dest = root.join("dest");
        let c = sync_dirs(&[root.join("missing-user"), root.join("missing-system")], &dest);
        assert_eq!(c, Counts::default());
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 같은 내용의 파일이 이미 있어도 이 앱이 쓴 것이 아니면 이 앱의 것으로 기록하지 않는다: 원본이 바뀌어도 고쳐 쓰지 않고, 원본이 없어져도 지우지 않는다.
    #[test]
    fn an_identical_file_it_did_not_write_is_never_claimed() {
        let root = temp("identical");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        put(&dest, "com.a.json", "a1");
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(c, Counts { user_owned: 1, ..Counts::default() });
        assert!(read(&dest, RECORD).is_none(), "nothing was written, so nothing is recorded");
        put(&src, "com.a.json", "a2");
        sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a1"), "the user's file is not overwritten");
        std::fs::remove_file(src.join("com.a.json")).unwrap();
        sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a1"), "the user's file is not removed");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 기록을 잃으면 이 앱이 쓴 파일인지 알 수 없다: 사용자의 것으로 보고 손대지 않는다.
    #[test]
    fn a_lost_record_leaves_the_files_alone() {
        let root = temp("record");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        sync_dirs(std::slice::from_ref(&src), &dest);
        std::fs::remove_file(dest.join(RECORD)).unwrap();
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest), Counts { user_owned: 1, ..Counts::default() });
        put(&src, "com.a.json", "a2");
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest).updated, 0);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// 원본 폴더를 읽지 못하면(권한, 일시적인 오류) 원본이 없어진 것이 아니다: 이 앱이 복사한 파일을 지우지 않는다.
    /// 폴더가 정말 없어졌을 때만 지운다.
    #[test]
    fn an_unreadable_source_folder_does_not_remove_the_copies() {
        let root = temp("unreadable-dir");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        sync_dirs(std::slice::from_ref(&src), &dest);
        chmod(&src, 0o000);
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        chmod(&src, 0o755);
        assert_eq!(c.removed, 0, "{c:?}");
        assert!(c.failed > 0, "the unreadable folder is reported: {c:?}");
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a1"));
        // 다시 읽을 수 있으면 그대로 이어진다
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest), Counts { unchanged: 1, ..Counts::default() });
        // 폴더가 정말 없어졌다(크롬을 지웠다): 복사한 그대로인 것은 지운다
        std::fs::remove_dir_all(&src).unwrap();
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest).removed, 1);
        assert!(read(&dest, "com.a.json").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 원본 파일을 읽지 못하면 그 파일이 없어진 것이 아니다: 복사본을 지우지도 고쳐 쓰지도 않는다. 뒤 폴더의 같은 이름으로 바꾸지도 않는다.
    #[test]
    fn an_unreadable_source_file_does_not_remove_or_replace_the_copy() {
        let root = temp("unreadable-file");
        let (user, system, dest) = (root.join("user"), root.join("system"), root.join("dest"));
        put(&user, "com.a.json", "a-user");
        put(&user, "com.b.json", "b-user");
        sync_dirs(&[user.clone(), system.clone()], &dest);
        put(&system, "com.a.json", "a-system");
        chmod(&user.join("com.a.json"), 0o000);
        chmod(&user.join("com.b.json"), 0o000);
        let c = sync_dirs(&[user.clone(), system.clone()], &dest);
        chmod(&user.join("com.a.json"), 0o644);
        chmod(&user.join("com.b.json"), 0o644);
        assert_eq!((c.removed, c.updated), (0, 0), "{c:?}");
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a-user"));
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b-user"));
        // 다시 읽을 수 있으면 이 앱의 것으로 그대로 이어진다(원본이 바뀌면 고쳐 쓴다)
        put(&user, "com.a.json", "a-user2");
        assert_eq!(sync_dirs(&[user, system], &dest).updated, 1);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a-user2"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 앞 폴더(사용자 폴더)를 읽지 못하면 그 폴더에 어떤 이름이 있는지 모른다: 뒤 폴더(시스템 폴더)의 같은 이름으로 이 앱의 복사본을 고쳐 쓰지 않는다.
    #[test]
    fn an_unreadable_earlier_folder_keeps_a_later_folder_from_replacing_the_copy() {
        let root = temp("unreadable-earlier");
        let (user, system, dest) = (root.join("user"), root.join("system"), root.join("dest"));
        put(&user, "com.a.json", "a-user");
        put(&system, "com.a.json", "a-system");
        put(&system, "com.b.json", "b-system");
        sync_dirs(&[user.clone(), system.clone()], &dest);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a-user"));
        put(&system, "com.b.json", "b-system2");
        chmod(&user, 0o000);
        let c = sync_dirs(&[user.clone(), system.clone()], &dest);
        chmod(&user, 0o755);
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a-user"), "the user folder's copy was replaced by the system folder's: {c:?}");
        assert!(c.failed > 0, "the unreadable folder is reported: {c:?}");
        // 앞 폴더에 없을 수도 있는 이름이라 뒤 폴더가 바뀌어도 고쳐 쓰지 않는다(앞 폴더를 다시 읽을 수 있으면 이어진다)
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b-system"));
        let c = sync_dirs(&[user, system], &dest);
        assert_eq!((c.updated, c.unchanged), (1, 1), "{c:?}");
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b-system2"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 파일을 바꾼 뒤 기록을 저장하기 전에 앱이 끝나도 그 파일은 이 앱의 것으로 남는다(기록을 먼저 쓴다): 다음에 원본이 바뀌면 고쳐 쓰고 없어지면 지운다.
    #[test]
    fn a_copy_written_just_before_a_crash_stays_ours() {
        let root = temp("crash");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        sync_dirs(std::slice::from_ref(&src), &dest);
        put(&src, "com.a.json", "a2");
        put(&src, "com.b.json", "b1");
        CRASH_BEFORE_FINAL_SAVE.with(|f| f.set(true));
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        CRASH_BEFORE_FINAL_SAVE.with(|f| f.set(false));
        assert_eq!((c.updated, c.copied), (1, 1), "{c:?}");
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a2"));
        put(&src, "com.a.json", "a3");
        put(&src, "com.b.json", "b2");
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        assert_eq!((c.updated, c.user_owned), (2, 0), "the files written before the crash were taken for the user's: {c:?}");
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a3"));
        assert_eq!(read(&dest, "com.b.json").as_deref(), Some("b2"));
        // 이어서 한 번 더 돌려도 그대로다(기록이 새 내용 하나로 정리됐다)
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest), Counts { unchanged: 2, ..Counts::default() });
        std::fs::remove_file(src.join("com.b.json")).unwrap();
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest).removed, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 기록을 먼저 쓰지 못하면 파일을 바꾸지 않는다(바꾼 파일이 기록에 없어 사용자의 것이 되지 않게).
    #[test]
    fn nothing_is_replaced_when_the_record_cannot_be_written_first() {
        let root = temp("record-fail");
        let (src, dest) = (root.join("src"), root.join("dest"));
        put(&src, "com.a.json", "a1");
        sync_dirs(std::slice::from_ref(&src), &dest);
        put(&src, "com.a.json", "a2");
        put(&src, "com.b.json", "b1");
        chmod(&dest, 0o555);
        let c = sync_dirs(std::slice::from_ref(&src), &dest);
        chmod(&dest, 0o755);
        assert_eq!((c.updated, c.copied), (0, 0), "{c:?}");
        assert!(c.failed > 0, "{c:?}");
        assert_eq!(read(&dest, "com.a.json").as_deref(), Some("a1"));
        assert_eq!(sync_dirs(std::slice::from_ref(&src), &dest), Counts { updated: 1, copied: 1, ..Counts::default() });
        let _ = std::fs::remove_dir_all(&root);
    }
}
