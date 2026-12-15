//! 크로미움이 시작할 때 만드는 앱 번들 복제본(`code_sign_clone`) 청소.
//!
//! 크로미움(맥)은 켜진 뒤 1초쯤 지나 실행 중인 앱 번들을 `<사용자 임시 폴더>/../X/<번들 ID>.code_sign_clone/code_sign_clone.<무작위 6자>/<앱 이름>.app.bundle`에
//! 복제한다(`chrome/browser/mac/code_sign_clone_manager.mm`, 기능 `MacAppCodeSignClone`). APFS 복제라 디스크는 거의 안 쓰고, 주 실행 파일만 원본과 같은 파일(하드 링크)이다.
//! 디스크의 앱이 업데이트로 바뀌어도 돌고 있는 코드의 서명 검증이 깨지지 않게 하려는 기능이다.
//!
//! 지우는 길은 하나뿐이다: 브라우저가 **정상 종료하는 순간** 소멸자가 정리 프로세스(`<헬퍼 실행 파일> --type=code-sign-clone-cleanup --unique-temp-dir-suffix=<6자>`)를
//! 새 프로세스 그룹으로 띄우고, 그 프로세스가 부모가 끝나길(ppid가 1이 되길) 기다렸다가 복제본 폴더를 지운다. 시작할 때의 낡은 복제본 검색은 없고(소스의 TODO),
//! `X/` 폴더는 맥을 다시 켤 때만 비워진다. 그래서 강제 종료(`kill -9`)·충돌·앱 자신의 감시 스레드가 프로세스를 끝낸 경우에는 소멸자가 돌지 않아 복제본이 영영 남는다
//! (2026-11-18: 1,182개, 하나가 약 400MB 크기라 APFS 복제의 실제 사용량이 적어도 수십~백 GB로 보인다). 우리 헬퍼도 정리 프로세스 종류를 정상으로 처리한다(실측).
//!
//! 이 모듈이 하는 일:
//! 1. **소유 표지**(`claim`): 이 실행의 복제본이 생기면 그 안에 `.tabripple-owner`(pid·프로세스 시작 시각)를 적는다. 복제본에는 주인을 알려 주는 기록이 없다.
//! 2. **청소**(`start` → `sweep`): 시작할 때 별도 스레드에서 낮은 우선순위로, 시간 한도 안에서 낡은 복제본을 지운다. 쓰이는 중인지는 이렇게 본다.
//!    - 소유 표지가 있으면 그 주인이 (pid와 시작 시각이 같은) 살아 있는가가 전부다.
//!    - 표지가 없으면(이 모듈이 생기기 전의 앱이 만든 것, 또는 아직 표지를 쓰기 전) 실행 중인 프로세스의 실행 파일 경로가 그 폴더 안인지,
//!      또는 복제본의 주 실행 파일과 같은 파일(inode)로 돌고 있는 프로세스가 있는지 본다. 있으면 쓰이는 중이다.
//!    - 막 만들어진 것(`MIN_AGE`)은 지우지 않는다. 이 실행의 복제본과 다른 앱(사용자가 쓰는 설치본, 다른 구동기의 앱)의 복제본도 지우지 않는다.
//!
//! 쓰이는 중인 복제본을 잘못 지워도 돌고 있는 앱은 죽지 않는다(실행 파일은 하드 링크라 그대로 열려 있다. 잃는 것은 업데이트로 디스크의 앱이 바뀌는 경우의 서명 검증 보호뿐이다).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// 이 앱의 번들 ID. 복제본 폴더 이름(`<번들 ID>.code_sign_clone`)에 쓰인다. `build.sh`가 시험 번들(--test-switches)에 `.test`를 붙이므로 여기서도 같이 바꾼다.
#[cfg(not(feature = "test-switches"))]
const BUNDLE_ID: &str = "com.tabripple.desktop";
#[cfg(feature = "test-switches")]
const BUNDLE_ID: &str = "com.tabripple.desktop.test";
const ROOT_SUFFIX: &str = ".code_sign_clone";
const CLONE_PREFIX: &str = "code_sign_clone.";
/// 복제본 폴더 안에 두는 소유 표지 파일.
const OWNER_FILE: &str = ".tabripple-owner";
/// 소유 표지가 없는 복제본은 이보다 새로 만들어졌으면 지우지 않는다: 만든 앱이 표지를 쓰기 전일 수 있다(`CLAIM_WINDOW`보다 길다).
const MIN_AGE: Duration = Duration::from_secs(120);
/// 한 번의 청소가 쓰는 시간. 넘으면 남은 것은 다음 실행으로 미룬다(복제본 하나를 지우는 데 보통 수십 ms다).
const BUDGET: Duration = Duration::from_secs(20);
/// 시작한 뒤 이 시간 안에 생긴 복제본을 이 실행의 것으로 찾는다(크로미움은 켜진 뒤 1초쯤에 만든다).
const CLAIM_WINDOW: Duration = Duration::from_secs(60);

/// 파일 하나를 가리키는 (장치, inode). 하드 링크는 이름이 달라도 같다.
pub type FileId = (u64, u64);

/// 복제본의 주인(소유 표지)이 지금 어떤 상태인가.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// 표지가 없거나 읽을 수 없다
    Unknown,
    /// 표지의 프로세스가 살아 있다
    Alive,
    /// 표지의 프로세스가 끝났다(또는 같은 pid를 다른 프로세스가 쓰고 있다)
    Dead,
}

/// 복제본 후보 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    /// 만들어진 뒤 지난 시간
    pub age: Duration,
    pub owner: Owner,
    /// 복제본 안 `Contents/MacOS/`의 일반 파일들의 (장치, inode). 주 실행 파일은 원본과 같은 파일이다.
    pub exe_ids: Vec<FileId>,
}

/// 지금 실행 중인 프로세스들에서 얻은 사실.
#[derive(Debug, Default, Clone)]
pub struct Running {
    /// 프로세스들의 실행 파일 경로
    pub paths: Vec<PathBuf>,
    /// 그 경로가 가리키는 파일의 (장치, inode)
    pub ids: HashSet<FileId>,
}

/// 청소가 한 일.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub found: usize,
    pub removed: usize,
    pub in_use: usize,
    pub young: usize,
    pub deferred: usize,
    pub failed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    InUse,
    Young,
    Stale,
}

/// 복제본 하나가 쓰이는 중인지 정한다(순수 함수).
/// `own`: 이 프로세스의 실행 파일 경로(복제본 안일 수 있다). 프로세스 목록에 이미 있어야 하지만 한 번 더 막는다.
pub fn judge(e: &Entry, running: &Running, own: Option<&Path>, min_age: Duration) -> Verdict {
    if own.is_some_and(|p| p.starts_with(&e.path)) {
        return Verdict::InUse;
    }
    match e.owner {
        Owner::Alive => Verdict::InUse,
        Owner::Dead => Verdict::Stale,
        Owner::Unknown => {
            if running.paths.iter().any(|p| p.starts_with(&e.path)) || e.exe_ids.iter().any(|id| running.ids.contains(id)) {
                Verdict::InUse
            } else if e.age < min_age {
                Verdict::Young
            } else {
                Verdict::Stale
            }
        }
    }
}

/// 지울 복제본을 오래된 것부터 고른다. 돌려주는 값은 (지울 목록, 쓰이는 중이라 남긴 개수, 너무 새로워 남긴 개수).
pub fn pick(entries: &[Entry], running: &Running, own: Option<&Path>, min_age: Duration) -> (Vec<PathBuf>, usize, usize) {
    let (mut in_use, mut young) = (0, 0);
    let mut stale: Vec<&Entry> = Vec::new();
    for e in entries {
        match judge(e, running, own, min_age) {
            Verdict::InUse => in_use += 1,
            Verdict::Young => young += 1,
            Verdict::Stale => stale.push(e),
        }
    }
    stale.sort_by(|a, b| b.age.cmp(&a.age));
    (stale.into_iter().map(|e| e.path.clone()).collect(), in_use, young)
}

// ---- 프로세스 정보 ----

/// 프로세스의 시작 시각(초, 마이크로초). 프로세스가 없으면 None.
fn start_time(pid: libc::pid_t) -> Option<(u64, u32)> {
    // SAFETY: `proc_bsdinfo`는 0으로 채워도 되는 평범한 구조체이고, 크기를 그대로 넘긴다.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: 위의 버퍼와 크기.
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    // 끝났지만 부모가 아직 거두지 않은 프로세스(좀비)는 프로세스 정보가 남아 있어도 이미 끝난 것이다(SZOMB = 5)
    (n == size && info.pbi_status != 5).then_some((info.pbi_start_tvsec, info.pbi_start_tvusec as u32))
}

fn pid_path(pid: libc::pid_t) -> Option<PathBuf> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: 버퍼 크기를 그대로 넘긴다. 실패(이미 끝난 프로세스, 다른 사용자의 프로세스)면 0 이하를 돌려준다.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(OsStr::from_bytes(&buf[..n as usize])))
}

/// 실행 중인 모든 프로세스의 실행 파일 경로와 파일 식별자. 목록을 얻지 못하면 None(그 경우 청소하지 않는다: 쓰이는 중인지 알 수 없다).
fn running_processes() -> Option<Running> {
    // SAFETY: 널 버퍼로 프로세스 개수만 묻는다.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return None;
    }
    // 묻는 사이에 늘어날 수 있어 여유를 둔다
    let cap = count as usize + count as usize / 2 + 64;
    let mut pids = vec![0 as libc::pid_t; cap];
    // SAFETY: `pids`는 `cap`개의 pid_t를 담는 버퍼이고, 크기는 바이트로 넘긴다.
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), (cap * std::mem::size_of::<libc::pid_t>()) as libc::c_int) };
    if got <= 0 {
        return None;
    }
    pids.truncate((got as usize).min(cap));
    let mut out = Running::default();
    for path in pids.into_iter().filter(|p| *p > 0).filter_map(pid_path) {
        if let Ok(m) = std::fs::metadata(&path) {
            out.ids.insert((m.dev(), m.ino()));
        }
        out.paths.push(path);
    }
    Some(out)
}

// ---- 소유 표지 ----

fn marker_text(pid: libc::pid_t) -> Option<String> {
    let (sec, usec) = start_time(pid)?;
    Some(format!("{pid} {sec} {usec}\n"))
}

/// 표지 글을 읽어 그 프로세스가 지금 살아 있는지 본다.
fn owner_of_text(text: &str) -> Owner {
    let mut it = text.split_whitespace();
    let (Some(pid), Some(sec), Some(usec)) = (it.next().and_then(|v| v.parse::<libc::pid_t>().ok()), it.next().and_then(|v| v.parse::<u64>().ok()), it.next().and_then(|v| v.parse::<u32>().ok())) else {
        return Owner::Unknown;
    };
    match start_time(pid) {
        Some(now) if now == (sec, usec) => Owner::Alive,
        _ => Owner::Dead,
    }
}

fn owner_of(clone_dir: &Path) -> Owner {
    match std::fs::read_to_string(clone_dir.join(OWNER_FILE)) {
        Ok(text) => owner_of_text(&text),
        Err(_) => Owner::Unknown,
    }
}

// ---- 복제본 폴더 찾기 ----

/// 복제본 폴더 이름인가(`code_sign_clone.` 뒤에 무작위 글자).
fn is_clone_name(name: &OsStr) -> bool {
    let b = name.as_bytes();
    b.starts_with(CLONE_PREFIX.as_bytes()) && b.len() > CLONE_PREFIX.len()
}

/// 복제본 안 `<앱>.app.bundle/Contents/MacOS/`의 일반 파일들의 식별자.
fn exe_ids_in(clone_dir: &Path) -> Vec<FileId> {
    let Ok(bundles) = std::fs::read_dir(clone_dir) else { return Vec::new() };
    let mut ids = Vec::new();
    for b in bundles.flatten() {
        let Ok(files) = std::fs::read_dir(b.path().join("Contents/MacOS")) else { continue };
        for f in files.flatten() {
            if let Ok(m) = std::fs::symlink_metadata(f.path()) {
                if m.is_file() {
                    ids.push((m.dev(), m.ino()));
                }
            }
        }
    }
    ids
}

/// `root`(`<번들 ID>.code_sign_clone`) 안의 복제본 폴더를 모은다. 심볼릭 링크와 일반 파일은 건너뛴다.
/// `max_age`가 있으면 그보다 오래된 폴더는 안을 읽지 않고 건너뛴다(수천 개가 쌓여 있어도 새것만 찾는 일이 가볍다).
pub fn scan(root: &Path, now: SystemTime, max_age: Option<Duration>) -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir(root) else { return Vec::new() };
    dir.flatten()
        .filter(|e| is_clone_name(&e.file_name()))
        .filter_map(|e| {
            let meta = std::fs::symlink_metadata(e.path()).ok()?;
            if !meta.is_dir() {
                return None;
            }
            // 만들어진 시각(APFS), 없으면 수정 시각. 시각을 모르면 가장 새것으로 보아 지우지 않는다.
            let born = meta.created().or_else(|_| meta.modified()).ok();
            let age = born.and_then(|t| now.duration_since(t).ok()).unwrap_or(Duration::ZERO);
            if max_age.is_some_and(|m| age > m) {
                return None;
            }
            Some(Entry { owner: owner_of(&e.path()), exe_ids: exe_ids_in(&e.path()), path: e.path(), age })
        })
        .collect()
}

/// 복제본 폴더들이 사는 폴더 후보: 이 프로세스가 복제본 안 경로로 돌고 있으면 그 부모, 그리고 시스템이 정한 자리(`<사용자 임시 폴더>/../X/<번들 ID>.code_sign_clone`).
/// 폴더가 아직 없으면 후보에서 빠진다.
fn roots(own: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let root_name = format!("{BUNDLE_ID}{ROOT_SUFFIX}");
    // 복제본 안의 경로는 `<root>/code_sign_clone.XXXX/<앱>.app.bundle/…`
    if let Some(p) = own {
        if let Some(root) = p.ancestors().find(|a| a.file_name().is_some_and(is_clone_name)).and_then(Path::parent) {
            if root.file_name().is_some_and(|n| n == root_name.as_str()) {
                out.push(root.to_path_buf());
            }
        }
    }
    let mut buf = vec![0u8; 1024];
    // SAFETY: 버퍼 크기를 그대로 넘긴다. 돌려주는 값은 끝의 0을 포함한 길이다.
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if n > 1 && n <= buf.len() {
        let temp = PathBuf::from(OsStr::from_bytes(&buf[..n - 1]));
        out.push(temp.join("..").join("X").join(&root_name));
    }
    // 심볼릭 링크(`/var` → `/private/var`)를 풀어 프로세스 경로와 같은 모양으로 맞추고, 같은 폴더를 두 번 세지 않는다
    let mut resolved: Vec<PathBuf> = Vec::new();
    for p in out.into_iter().filter_map(|p| std::fs::canonicalize(p).ok()) {
        if !resolved.contains(&p) {
            resolved.push(p);
        }
    }
    resolved
}

// ---- 청소 ----

/// 낡은 복제본을 지운다. `since`가 있으면 그 시각 이후에 만들어진 복제본만 대상으로 한다(시험이 사용자의 복제본을 건드리지 않으려는 용도).
pub fn sweep(since: Option<SystemTime>, min_age: Duration, budget: Duration) -> Summary {
    let start = Instant::now();
    let now = SystemTime::now();
    let own = pid_path(std::process::id() as libc::pid_t);
    let mut summary = Summary::default();
    let Some(running) = running_processes() else {
        tabripple_core::trace::log("clone sweep: skipped, cannot list running processes");
        return summary;
    };
    for root in roots(own.as_deref()) {
        let max_age = since.map(|s| now.duration_since(s).unwrap_or(Duration::ZERO));
        let entries = scan(&root, now, max_age);
        summary.found += entries.len();
        let (stale, in_use, young) = pick(&entries, &running, own.as_deref(), min_age);
        summary.in_use += in_use;
        summary.young += young;
        // 남기는 복제본은 이유를 로그에 남긴다(몇 개 안 된다: 쓰이는 중인 것은 실행 중인 앱 수만큼이다)
        for e in entries.iter().filter(|e| judge(e, &running, own.as_deref(), min_age) != Verdict::Stale).take(8) {
            tabripple_core::trace::log(format!("clone sweep: keep {} owner {:?} age {}s: {:?}", e.path.file_name().unwrap_or_default().to_string_lossy(), e.owner, e.age.as_secs(), judge(e, &running, own.as_deref(), min_age)));
        }
        for (i, dir) in stale.iter().enumerate() {
            if start.elapsed() >= budget {
                summary.deferred += stale.len() - i;
                break;
            }
            match std::fs::remove_dir_all(dir) {
                Ok(()) => summary.removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    summary.failed += 1;
                    tabripple_core::trace::log(format!("clone sweep: cannot remove {}: {e}", dir.display()));
                }
            }
        }
    }
    summary
}

/// 이 실행의 복제본을 찾아 소유 표지를 적는다. 크로미움이 만든 뒤 1초쯤이면 나타난다: 이 실행이 시작한 뒤에 만들어졌고, 주 실행 파일이 이 프로세스의 실행 파일과
/// 같은 파일(하드 링크)이며 아직 표지가 없는 폴더를 고른다. 같은 파일로 동시에 뜬 다른 실행이 있어도 표지는 `create_new`로 먼저 쓰는 쪽이 갖는다
/// (서로 바뀌어도 둘 다 살아 있는 동안은 보호되고, 한쪽이 끝나면 다른 쪽의 복제본이 낡은 것으로 보일 수 있으나 그 복제본을 잃어도 앱은 영향이 없다).
fn claim(pid: libc::pid_t, window: Duration) -> Option<PathBuf> {
    let text = marker_text(pid)?;
    let exe = std::env::current_exe().ok()?;
    let me = std::fs::metadata(&exe).ok()?;
    let me_id = (me.dev(), me.ino());
    // 이 프로세스가 시작한 뒤에 만들어진 것만 본다(시계 오차 5초). 청소 스레드는 CEF 초기화가 끝난 뒤에 시작하므로 프로세스 시작 시각을 기준으로 한다
    let (sec, usec) = start_time(pid)?;
    let proc_start = SystemTime::UNIX_EPOCH + Duration::new(sec, usec * 1000);
    let started = Instant::now();
    while started.elapsed() < window {
        let now = SystemTime::now();
        let since_start = now.duration_since(proc_start).unwrap_or(Duration::ZERO) + Duration::from_secs(5);
        for root in roots(None) {
            for e in scan(&root, now, Some(since_start)) {
                if e.owner == Owner::Unknown && e.exe_ids.contains(&me_id) {
                    let marker = e.path.join(OWNER_FILE);
                    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).open(&marker) {
                        use std::io::Write;
                        if f.write_all(text.as_bytes()).is_ok() {
                            return Some(e.path);
                        }
                        let _ = std::fs::remove_file(&marker);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

/// 시작할 때 부른다: 낮은 우선순위 스레드에서 이 실행의 복제본에 소유 표지를 적고, 낡은 복제본을 지운다. 시작을 늦추지 않고, 실패해도 앱에는 영향이 없다.
/// 시험 빌드는 `TABRIPPLE_CLONE_SWEEP_SINCE`(유닉스 초)가 있을 때만 청소하고, 그 시각 이후의 복제본만 지운다: 시험이 돌 때마다 사용자의 복제본을 지우지 않게 한다.
pub fn start() {
    // 청소에 앞서 표지부터 쓴다: 이 실행의 복제본이 곧 생긴다
    #[cfg(feature = "test-switches")]
    let claim_clone = test_clone_enabled();
    #[cfg(not(feature = "test-switches"))]
    let claim_clone = true;
    if claim_clone {
        let spawned = std::thread::Builder::new().name("clone-claim".into()).spawn(|| {
            // SAFETY: 현재 스레드에만 거는 우선순위 설정이다(PRIO_DARWIN_THREAD = 3, PRIO_DARWIN_BG = 0x1000).
            unsafe { libc::setpriority(3, 0, 0x1000) };
            match claim(std::process::id() as libc::pid_t, CLAIM_WINDOW) {
                Some(dir) => tabripple_core::trace::log(format!("clone claim: marked {}", dir.display())),
                None => tabripple_core::trace::log("clone claim: no clone of this run found"),
            }
        });
        if let Err(e) = spawned {
            tabripple_core::trace::log(format!("clone claim: cannot start thread: {e}"));
        }
    }
    #[cfg(feature = "test-switches")]
    let (since, min_age) = match test_since() {
        Some(s) => (Some(s), test_min_age()),
        None => return,
    };
    #[cfg(not(feature = "test-switches"))]
    let (since, min_age) = (None, MIN_AGE);
    let spawned = std::thread::Builder::new().name("clone-sweep".into()).spawn(move || {
        // SAFETY: 위와 같다.
        unsafe { libc::setpriority(3, 0, 0x1000) };
        let begun = Instant::now();
        let s = sweep(since, min_age, BUDGET);
        tabripple_core::trace::log(format!(
            "clone sweep: {} found, {} removed, {} in use, {} too new, {} deferred, {} failed ({} ms)",
            s.found,
            s.removed,
            s.in_use,
            s.young,
            s.deferred,
            s.failed,
            begun.elapsed().as_millis()
        ));
    });
    if let Err(e) = spawned {
        tabripple_core::trace::log(format!("clone sweep: cannot start thread: {e}"));
    }
}

/// 시험 빌드 전용: 복제본 기능을 켠 실행인가(`TABRIPPLE_CODE_SIGN_CLONE=1`).
#[cfg(feature = "test-switches")]
fn test_clone_enabled() -> bool {
    std::env::var("TABRIPPLE_CODE_SIGN_CLONE").is_ok_and(|v| v == "1")
}

/// 시험 빌드 전용: 청소 대상을 이 시각(유닉스 초) 이후의 복제본으로 한정한다. 값이 없으면 청소하지 않는다.
#[cfg(feature = "test-switches")]
fn test_since() -> Option<SystemTime> {
    let secs: u64 = std::env::var("TABRIPPLE_CLONE_SWEEP_SINCE").ok()?.parse().ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// 시험 빌드 전용: "너무 새로 만들어졌다"의 기준(초). 시험은 방금 강제로 끝낸 앱의 복제본을 바로 지워 보려고 0을 준다. 없으면 제품과 같은 값이다.
#[cfg(feature = "test-switches")]
fn test_min_age() -> Duration {
    std::env::var("TABRIPPLE_CLONE_SWEEP_MIN_AGE").ok().and_then(|v| v.parse().ok()).map_or(MIN_AGE, Duration::from_secs)
}

/// 시험 빌드 전용: 크로미움의 복제본 기능(`MacAppCodeSignClone`)을 끈다. 시험 구동기는 앱을 강제로 끝내는 일이 많아 복제본이 쌓이기 때문이다.
/// 청소를 시험하는 단계만 환경 변수 `TABRIPPLE_CODE_SIGN_CLONE=1`로 다시 켠다. 릴리스는 늘 켜 둔다(디스크의 앱이 바뀌어도 돌고 있는 코드의 서명이 유효하도록).
#[cfg(feature = "test-switches")]
pub fn apply_test_switch(command_line: &mut cef::CommandLine) {
    use cef::{CefString, ImplCommandLine};
    if test_clone_enabled() {
        return;
    }
    let key = CefString::from("disable-features");
    let existing = CefString::from(&command_line.switch_value(Some(&key))).to_string();
    command_line.remove_switch(Some(&key));
    command_line.append_switch_with_value(Some(&key), Some(&CefString::from(crate::privacy::merge_features(&existing, &["MacAppCodeSignClone"]).as_str())));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clone_root() -> PathBuf {
        PathBuf::from(format!("/private/var/folders/aa/bb/X/{BUNDLE_ID}.code_sign_clone"))
    }

    fn entry(name: &str, age_secs: u64, owner: Owner) -> Entry {
        Entry { path: clone_root().join(name), age: Duration::from_secs(age_secs), owner, exe_ids: vec![(1, 100)] }
    }

    fn exe_in(name: &str) -> PathBuf {
        clone_root().join(name).join("TabRipple Desktop.app.bundle/Contents/MacOS/TabRipple Desktop")
    }

    fn running(paths: &[PathBuf], ids: &[FileId]) -> Running {
        Running { paths: paths.to_vec(), ids: ids.iter().copied().collect() }
    }

    fn p(name: &str) -> PathBuf {
        clone_root().join(name)
    }

    #[test]
    fn a_marked_clone_is_decided_by_its_owner_alone() {
        let r = running(&[], &[]);
        assert_eq!(judge(&entry("code_sign_clone.AAAAAA", 9000, Owner::Alive), &r, None, MIN_AGE), Verdict::InUse);
        assert_eq!(judge(&entry("code_sign_clone.BBBBBB", 9000, Owner::Dead), &r, None, MIN_AGE), Verdict::Stale);
        // 주인이 죽었으면 막 만들어졌어도 낡은 것이다(표지는 살아 있는 주인이 쓴다)
        assert_eq!(judge(&entry("code_sign_clone.CCCCCC", 2, Owner::Dead), &r, None, MIN_AGE), Verdict::Stale);
        // 표지가 있어도 프로세스 경로만으로는 쓰이는 중이 되지 않는다(주인이 죽었다)
        let held = running(&[exe_in("code_sign_clone.BBBBBB")], &[]);
        assert_eq!(judge(&entry("code_sign_clone.BBBBBB", 9000, Owner::Dead), &held, None, MIN_AGE), Verdict::Stale);
    }

    #[test]
    fn an_unmarked_clone_is_in_use_when_a_process_path_is_inside_or_shares_the_main_executable() {
        let e = entry("code_sign_clone.AAAAAA", 9000, Owner::Unknown);
        assert_eq!(judge(&e, &running(&[exe_in("code_sign_clone.AAAAAA")], &[]), None, MIN_AGE), Verdict::InUse);
        // 사용자가 쓰는 설치본처럼 경로의 이름은 원본으로 바뀌었어도 같은 파일(inode)로 돌고 있다
        assert_eq!(judge(&e, &running(&[PathBuf::from("/Applications/TabRipple Desktop.app/Contents/MacOS/TabRipple Desktop")], &[(1, 100)]), None, MIN_AGE), Verdict::InUse);
        // 다른 파일로 도는 프로세스뿐이면 낡은 것이다
        assert_eq!(judge(&e, &running(&[PathBuf::from("/usr/sbin/cfprefsd")], &[(1, 999)]), None, MIN_AGE), Verdict::Stale);
    }

    #[test]
    fn an_unmarked_young_clone_is_left_alone_but_a_marked_dead_one_is_not() {
        let r = running(&[], &[]);
        assert_eq!(judge(&entry("code_sign_clone.NEWNEW", 3, Owner::Unknown), &r, None, MIN_AGE), Verdict::Young);
        assert_eq!(judge(&entry("code_sign_clone.OLDOLD", 600, Owner::Unknown), &r, None, MIN_AGE), Verdict::Stale);
    }

    #[test]
    fn the_clone_this_process_runs_from_is_never_picked_even_if_everything_else_says_stale() {
        let own = exe_in("code_sign_clone.AAAAAA");
        let e = entry("code_sign_clone.AAAAAA", 9000, Owner::Dead);
        assert_eq!(judge(&e, &running(&[], &[]), Some(&own), MIN_AGE), Verdict::InUse);
    }

    #[test]
    fn pick_orders_the_stale_ones_oldest_first_and_counts_the_rest() {
        let entries = [
            entry("code_sign_clone.AAAAAA", 5000, Owner::Dead),
            entry("code_sign_clone.BBBBBB", 9000, Owner::Alive),
            entry("code_sign_clone.CCCCCC", 7000, Owner::Dead),
            entry("code_sign_clone.DDDDDD", 4, Owner::Unknown),
        ];
        let (stale, in_use, young) = pick(&entries, &running(&[], &[]), None, MIN_AGE);
        assert_eq!(stale, vec![p("code_sign_clone.CCCCCC"), p("code_sign_clone.AAAAAA")]);
        assert_eq!((in_use, young), (1, 1));
    }

    #[test]
    fn a_path_prefix_that_is_only_a_string_prefix_does_not_hold_the_clone() {
        // `code_sign_clone.AAAAAA`와 `code_sign_clone.AAAAAAB`: 문자열 접두사가 아니라 경로 성분으로 비교해야 한다
        let e = entry("code_sign_clone.AAAAAA", 5000, Owner::Unknown);
        assert_eq!(judge(&e, &running(&[exe_in("code_sign_clone.AAAAAAB")], &[(1, 5)]), None, MIN_AGE), Verdict::Stale);
    }

    #[test]
    fn owner_text_is_alive_only_for_the_same_pid_with_the_same_start_time() {
        let me = std::process::id() as libc::pid_t;
        let text = marker_text(me).expect("own start time");
        assert_eq!(owner_of_text(&text), Owner::Alive);
        // 같은 pid, 다른 시작 시각(pid 재사용)
        let (sec, usec) = start_time(me).unwrap();
        assert_eq!(owner_of_text(&format!("{me} {} {usec}", sec - 5)), Owner::Dead);
        // 없는 pid
        assert_eq!(owner_of_text("2147483000 1 1"), Owner::Dead);
        // 깨진 글
        assert_eq!(owner_of_text("garbage"), Owner::Unknown);
        assert_eq!(owner_of_text(""), Owner::Unknown);
    }

    #[test]
    fn a_killed_child_the_parent_has_not_reaped_yet_is_not_an_alive_owner() {
        // 부모(시험을 돌리는 쪽)가 `wait`하기 전의 좀비: 구동기가 앱을 SIGKILL로 끝내고 거두기 전에도 복제본이 낡은 것으로 보여야 한다
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let text = marker_text(pid).expect("alive child");
        assert_eq!(owner_of_text(&text), Owner::Alive);
        unsafe { libc::kill(pid, libc::SIGKILL) };
        // 좀비가 되기를 기다린다(거두지 않는다)
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && start_time(pid).is_some() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(owner_of_text(&text), Owner::Dead);
        let _ = child.wait();
    }

    #[test]
    fn scan_reads_owner_exe_ids_and_skips_non_clone_entries_and_symlinks() {
        let root = std::env::temp_dir().join(format!("tr-clone-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let a = root.join("code_sign_clone.AbC123/TabRipple Desktop.app.bundle/Contents/MacOS");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("TabRipple Desktop"), b"bin").unwrap();
        std::fs::write(root.join("code_sign_clone.AbC123").join(OWNER_FILE), marker_text(std::process::id() as libc::pid_t).unwrap()).unwrap();
        std::fs::create_dir_all(root.join("something_else")).unwrap();
        std::fs::create_dir_all(root.join("code_sign_clone.")).unwrap();
        std::fs::write(root.join("code_sign_clone.file"), b"x").unwrap();
        let outside = std::env::temp_dir().join(format!("tr-clone-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("code_sign_clone.link")).unwrap();

        let got = scan(&root, SystemTime::now(), None);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].path, root.join("code_sign_clone.AbC123"));
        assert_eq!(got[0].owner, Owner::Alive);
        let m = std::fs::metadata(a.join("TabRipple Desktop")).unwrap();
        assert_eq!(got[0].exe_ids, vec![(m.dev(), m.ino())]);
        assert!(got[0].age < Duration::from_secs(60));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn the_process_list_contains_this_test_binary_and_its_file_id() {
        // 옆 시험(`tr-clone-link-*`)이 이 시험 바이너리에 하드 링크를 거는 사이에는 커널이 알려 주는 제 경로가 링크 이름으로 바뀐다:
        // 목록을 뜬 때와 제 경로를 물은 때의 이름이 같을 때까지 다시 뜬다
        let (running, me) = (0..20)
            .find_map(|_| {
                let running = running_processes().expect("process list");
                let me = pid_path(std::process::id() as libc::pid_t).expect("own path");
                running.paths.contains(&me).then_some((running, me))
            })
            .expect("own path in the process list");
        let m = std::fs::metadata(&me).unwrap();
        assert!(running.ids.contains(&(m.dev(), m.ino())));
        // 이 바이너리를 품은 폴더(표지 없음)는 쓰이는 중으로 본다
        let e = Entry { path: me.parent().unwrap().to_path_buf(), age: Duration::from_secs(9999), owner: Owner::Unknown, exe_ids: Vec::new() };
        assert_eq!(judge(&e, &running, None, MIN_AGE), Verdict::InUse);
    }

    #[test]
    fn roots_only_name_this_apps_clone_folder() {
        let own = p("code_sign_clone.AAAAAA").join("TabRipple Desktop.app.bundle/Contents/MacOS/TabRipple Desktop");
        for r in roots(Some(&own)) {
            assert!(r.ends_with(format!("{BUNDLE_ID}.code_sign_clone")), "{r:?}");
        }
    }

    /// 같은 파일을 하드 링크로 품은 복제본은 원본과 같은 inode를 보이고, 그 프로세스가 돌고 있으면 쓰이는 중으로 본다(표지가 없는 낡은 복제본의 보호).
    #[test]
    fn a_hard_linked_executable_makes_an_unmarked_clone_look_in_use_while_that_binary_runs() {
        let me = std::env::current_exe().unwrap();
        let root = std::env::temp_dir().join(format!("tr-clone-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let macos = root.join("code_sign_clone.LINKED/TabRipple Desktop.app.bundle/Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::hard_link(&me, macos.join("TabRipple Desktop")).unwrap();
        let entries = scan(&root, SystemTime::now() + Duration::from_secs(1000), None);
        assert_eq!(entries.len(), 1);
        let running = running_processes().unwrap();
        let (stale, in_use, _) = pick(&entries, &running, None, MIN_AGE);
        assert!(stale.is_empty(), "{stale:?}");
        assert_eq!(in_use, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_owner_marker_goes_to_whoever_writes_it_first() {
        // `claim`은 실제 시스템 폴더만 본다(GUI 시험 `clone` 단계가 실제로 본다). 여기서는 표지를 쓰는 부분(create_new)이 먼저 쓴 쪽만 이기는 것을 확인한다.
        let dir = std::env::temp_dir().join(format!("tr-clone-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(OWNER_FILE);
        let first = std::fs::OpenOptions::new().write(true).create_new(true).open(&marker);
        let second = std::fs::OpenOptions::new().write(true).create_new(true).open(&marker);
        assert!(first.is_ok() && second.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_the_picked_directories_keeps_the_live_ones() {
        let root = std::env::temp_dir().join(format!("tr-clone-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stale = root.join("code_sign_clone.STALE1");
        let live = root.join("code_sign_clone.LIVE11");
        for d in [&stale, &live] {
            std::fs::create_dir_all(d.join("TabRipple Desktop.app.bundle/Contents/MacOS")).unwrap();
            std::fs::write(d.join("TabRipple Desktop.app.bundle/Contents/MacOS/f"), b"bin").unwrap();
        }
        std::fs::write(stale.join(OWNER_FILE), "2147483000 1 1\n").unwrap();
        std::fs::write(live.join(OWNER_FILE), marker_text(std::process::id() as libc::pid_t).unwrap()).unwrap();
        let entries = scan(&root, SystemTime::now() + Duration::from_secs(1000), None);
        let (picked, in_use, _) = pick(&entries, &Running::default(), None, MIN_AGE);
        assert_eq!(picked, vec![stale.clone()]);
        assert_eq!(in_use, 1);
        for d in picked {
            std::fs::remove_dir_all(d).unwrap();
        }
        assert!(!stale.exists() && live.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
