//! 디스크에 쓰는 사용자 데이터의 암호화 금고.
//!
//! 탭 복사본(그림 타일·글자·링크·색인), 세션, 보관 목록, 에이전트 기록은 모두 이 금고를 거쳐 디스크에 쓴다. 이 앱 밖의 프로그램이 파일을 읽어도
//! 무작위 바이트만 보이게 하려는 것이다.
//!
//! - 암호: XChaCha20-Poly1305(RustCrypto `chacha20poly1305`, 인증 암호). 파일마다(기록은 줄마다) 운영체제 난수로 만든 192비트 nonce를 새로 쓴다.
//!   nonce가 길어 무작위로 골라도 겹칠 걱정이 없다.
//! - 파일 모양: `TRV1`(4바이트) + nonce(24바이트) + 암호문과 인증 태그(16바이트). 추가 인증 데이터(AAD)는 `TRV1` + 논리 이름(`session`,
//!   `copy/<id>/t0` 등)이라, 파일을 다른 자리로 옮기거나 바꿔치면 열리지 않는다.
//! - 키: 256비트 무작위 키 하나. 어디서 받는지는 [`KeyProvider`]가 정한다(제품은 macOS 키체인 `crate::keychain`, 시험은 메모리에 주입한 키).
//!   키는 디스크에 쓰지 않는다.
//! - 키를 받지 못하면(키체인 거부·잠김) 금고는 "메모리 전용"이 된다: 아무것도 디스크에 쓰지 않고, 이미 있는 암호 파일은 건드리지 않는다.
//! - 열기 결과는 [`Loaded`]로 나눈다: 없음 / 열림 / 옛 평문 / 깨짐 / 키 없음. 인증에 실패한 파일은 깨진 것으로 다루고 절대 패닉하지 않는다.
//!
//! 파일은 모두 소유자만 읽고 쓰는 권한(파일 0600, 폴더 0700)으로 처음부터 만들고, 임시 파일에 쓴 뒤 이름을 바꿔 쓰다 끊겨도 옛 파일이 남는다.
//! 임시 파일에도 암호문만 들어간다.
use base64::Engine;
use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::{Aead, OsRng, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use zeroize::Zeroizing;

/// 키 길이(바이트).
pub const KEY_LEN: usize = 32;
const MAGIC: &[u8; 4] = b"TRV1";
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// 파일 시스템이 읽기를 거부할 때 다시 시도하는 횟수.
const READ_TRIES: usize = 3;
/// 암호화한 기록 줄의 머리.
const LINE_PREFIX: &str = "TRV1:";
/// 에이전트 동작 기록(`agent.log`) 줄의 암호 이름(AAD). 에이전트 크레이트가 쓰고, 시험 구동기가 같은 이름으로 푼다.
pub const AGENT_LOG_LABEL: &str = "agent-log";

pub type KeyBytes = Zeroizing<[u8; KEY_LEN]>;

/// 키를 받지 못한 이유. 사용자 데이터는 들어 있지 않다(로그에 그대로 남긴다).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyError {
    pub reason: &'static str,
    /// 운영체제가 준 오류 번호(키체인의 OSStatus 등).
    pub code: Option<i32>,
}

impl KeyError {
    pub fn new(reason: &'static str) -> KeyError {
        KeyError { reason, code: None }
    }
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(c) => write!(f, "{} (status {c})", self.reason),
            None => write!(f, "{}", self.reason),
        }
    }
}

/// 데이터 키를 내주는 곳. macOS는 키체인(`crate::keychain::MacKeychain`), 나중에 Windows는 DPAPI로 감싼 키를 같은 자리에 넣는다.
pub trait KeyProvider: Send + Sync {
    /// 저장된 키를 읽고, 아직 없으면 새로 만들어 저장한 뒤 돌려준다. 읽을 수 없으면(거부·잠김) 새로 만들지 않고 오류를 돌려준다.
    fn load_or_create(&self) -> Result<KeyBytes, KeyError>;
}

/// 키를 내주지 못하는 곳(키체인 거부를 흉내 내는 시험용, 키 저장소가 없는 플랫폼).
pub struct Unavailable(pub &'static str);

impl KeyProvider for Unavailable {
    fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
        Err(KeyError::new(self.0))
    }
}

/// 이미 가진 키 바이트를 `KeyBytes`로 감싼다(시험이 키체인을 흉내 낼 때).
pub fn key_from(k: &[u8; KEY_LEN]) -> KeyBytes {
    Zeroizing::new(*k)
}

/// 운영체제 난수로 새 키를 만든다.
pub fn random_key() -> Result<KeyBytes, KeyError> {
    let mut k = Zeroizing::new([0u8; KEY_LEN]);
    OsRng.try_fill_bytes(k.as_mut()).map_err(|_| KeyError::new("the system random source failed"))?;
    Ok(k)
}

/// 파일을 열어 본 결과.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// 파일이 없다.
    Missing,
    /// 복호화한 내용.
    Opened(Vec<u8>),
    /// 암호화 이전 판이 남긴 평문. 부르는 쪽이 옮겨 쓰거나(암호화해서) 지운다.
    Legacy(Vec<u8>),
    /// 암호 파일이지만 열리지 않는다(잘렸다, 바뀌었다, 다른 키로 썼다).
    Corrupt,
    /// 암호 파일인데 키가 없다(메모리 전용 실행). 지우지 말고 그대로 둔다.
    Locked,
}

/// 암호화 금고. 복제는 같은 키를 가리킨다.
#[derive(Clone)]
pub struct Vault(Arc<Inner>);

struct Inner {
    /// 키가 있으면 암호 객체. 키체인이 늦게 열리면(`Vault::retry`) 나중에 채워진다.
    cipher: RwLock<Option<Arc<XChaCha20Poly1305>>>,
    /// 키를 받지 못한 이유(키가 있으면 None). 사용자에게 알리고 다시 시도하게 하는 데 쓴다.
    why: Mutex<Option<KeyError>>,
    /// 키를 늦게 받은 직후(`Vault::retry_held`)부터 부른 쪽이 옛 데이터를 읽고 합치기를 끝내고 `release_writes`를 부를 때까지 쓰기를 막는다.
    /// 읽기는 되지만 쓰기는 `Ok(false)`(메모리 전용 때와 같다)라서, 합치기 전에 자동 저장이 디스크의 옛 세션·보관 목록을 덮어쓰지 못한다.
    held: AtomicBool,
}

impl Inner {
    fn new(cipher: Option<XChaCha20Poly1305>, why: Option<KeyError>) -> Arc<Inner> {
        Arc::new(Inner { cipher: RwLock::new(cipher.map(Arc::new)), why: Mutex::new(why), held: AtomicBool::new(false) })
    }

    fn cipher(&self) -> Option<Arc<XChaCha20Poly1305>> {
        self.cipher.read().unwrap().clone()
    }
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.persistent() { "Vault(encrypted)" } else { "Vault(memory-only)" })
    }
}

/// 기본값은 이 프로세스 동안만 쓰는 무작위 키다: 디스크의 내용은 같은 프로세스 안에서만 열리고, 키체인에는 손대지 않는다.
/// 제품(앱)은 키체인 금고를 직접 넣는다.
impl Default for Vault {
    fn default() -> Self {
        Vault::ephemeral()
    }
}

impl Vault {
    /// 키를 받아 금고를 연다. 받지 못하면 메모리 전용 금고를 돌려주고 경고를 남긴다(이유만, 데이터는 없다).
    pub fn open(provider: &dyn KeyProvider) -> Vault {
        match provider.load_or_create() {
            Ok(key) => Vault::with_key(&key),
            Err(e) => {
                crate::trace::log(format!("WARNING: vault key unavailable: {e}; copies, session and archive are kept in memory only for this run"));
                Vault(Inner::new(None, Some(e)))
            }
        }
    }

    /// 키를 못 받은 금고가 키체인에서 다시 키를 받아 본다. 받으면 지금부터 디스크에 쓰고 true. 이미 키가 있으면 true, 또 못 받으면 false(이유는 새로 바뀐다).
    /// 키체인 호출은 허락 창을 기다릴 수 있어 막히는 스레드에서 부른다. 같은 금고를 가진 모든 곳(세션·보관 목록·기록)이 곧바로 이 키를 쓰므로,
    /// 부른 쪽은 그동안 메모리에만 있던 것을 디스크의 옛 내용과 맞추는 일(`Controller::vault_unlocked`)을 이어서 해야 한다.
    pub fn retry(&self, provider: &dyn KeyProvider) -> bool {
        self.retry_inner(provider, false)
    }

    /// `retry`와 같되, 키를 받은 뒤에도 쓰기는 `release_writes`를 부를 때까지 막아 둔다(읽기는 바로 된다).
    /// 그동안 메모리에만 있던 것을 디스크의 옛 내용과 합치는 쪽(`Controller::vault_unlocked`)이 옛 내용을 먼저 읽고 합친 다음에 쓰기를 열기 위한 것이다:
    /// 키를 받자마자 쓰기가 열리면 합치기 전에 도는 자동 저장이 디스크의 옛 세션·보관 목록을 덮어쓴다.
    pub fn retry_held(&self, provider: &dyn KeyProvider) -> bool {
        self.retry_inner(provider, true)
    }

    fn retry_inner(&self, provider: &dyn KeyProvider, hold: bool) -> bool {
        if self.persistent() {
            return true;
        }
        match provider.load_or_create() {
            Ok(key) => {
                // 막는 표시를 키보다 먼저 올린다: 키가 보이는 순간부터 쓰기는 이미 막혀 있어야 한다
                if hold {
                    self.0.held.store(true, Ordering::SeqCst);
                }
                *self.0.cipher.write().unwrap() = Some(Arc::new(XChaCha20Poly1305::new((&*key).into())));
                *self.0.why.lock().unwrap() = None;
                crate::trace::log(if hold { "vault key received on retry; saving to disk resumes once the old data is merged" } else { "vault key received on retry; saving to disk resumes" });
                true
            }
            Err(e) => {
                crate::trace::log(format!("WARNING: vault key still unavailable: {e}"));
                *self.0.why.lock().unwrap() = Some(e);
                false
            }
        }
    }

    /// `retry_held`가 막아 둔 쓰기를 연다. 막혀 있었으면 true.
    pub fn release_writes(&self) -> bool {
        self.0.held.swap(false, Ordering::SeqCst)
    }

    /// 쓰기가 막혀 있다(키는 받았지만 옛 데이터를 합치는 중이다).
    pub fn writes_held(&self) -> bool {
        self.0.held.load(Ordering::SeqCst)
    }

    /// 키를 받지 못한 이유(키가 있으면 None).
    pub fn unavailable(&self) -> Option<KeyError> {
        self.0.why.lock().unwrap().clone()
    }

    pub fn with_key(key: &[u8; KEY_LEN]) -> Vault {
        Vault(Inner::new(Some(XChaCha20Poly1305::new(key.into())), None))
    }

    /// 이 프로세스 동안만 쓰는 무작위 키(시험·라이브러리 기본값). 프로세스 안의 모든 기본 금고가 같은 키를 쓴다.
    pub fn ephemeral() -> Vault {
        static KEY: OnceLock<Option<KeyBytes>> = OnceLock::new();
        match KEY.get_or_init(|| random_key().ok()) {
            Some(k) => Vault::with_key(k),
            None => Vault::memory_only(),
        }
    }

    /// 키 없이: 디스크에 아무것도 쓰지 않는다.
    pub fn memory_only() -> Vault {
        Vault(Inner::new(None, None))
    }

    /// 디스크에 쓸 수 있다(키가 있다).
    pub fn persistent(&self) -> bool {
        self.0.cipher.read().unwrap().is_some()
    }

    fn aad(label: &str) -> Vec<u8> {
        let mut a = MAGIC.to_vec();
        a.extend_from_slice(label.as_bytes());
        a
    }

    /// 암호화한다. 키가 없거나 난수를 얻지 못하면 None.
    pub fn seal(&self, label: &str, plain: &[u8]) -> Option<Vec<u8>> {
        let cipher = self.0.cipher()?;
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.try_fill_bytes(&mut nonce).ok()?;
        let aad = Self::aad(label);
        let ct = cipher.encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: &aad }).ok()?;
        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ct.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Some(out)
    }

    /// 복호화한다. 머리가 없으면 옛 평문(`Legacy`), 인증에 실패하면 `Corrupt`.
    pub fn unseal(&self, label: &str, data: &[u8]) -> Loaded {
        if !data.starts_with(MAGIC) {
            return Loaded::Legacy(data.to_vec());
        }
        let Some(cipher) = self.0.cipher() else { return Loaded::Locked };
        if data.len() < MAGIC.len() + NONCE_LEN + TAG_LEN {
            return Loaded::Corrupt;
        }
        let (nonce, ct) = data[MAGIC.len()..].split_at(NONCE_LEN);
        let aad = Self::aad(label);
        match cipher.decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad }) {
            Ok(plain) => Loaded::Opened(plain),
            Err(_) => Loaded::Corrupt,
        }
    }

    /// 파일을 읽어 연다. 파일이 없으면 `Missing`. 파일 시스템이 읽기를 거부하면(권한, 입출력 오류, 일시적인 잠김 등) 짧게 다시 시도하고,
    /// 그래도 안 되면 깨진 것으로 보지 않고 `Locked`로 돌려준다: 부르는 쪽은 지우지 말고 그대로 두어야 한다. 이유가 필요하면 `read_io`를 쓴다.
    pub fn read(&self, path: &Path, label: &str) -> Loaded {
        match self.read_io(path, label) {
            Ok(loaded) => loaded,
            Err(e) => {
                crate::trace::log(format!("{label}: file could not be read ({}); left in place", e.kind()));
                Loaded::Locked
            }
        }
    }

    /// `read`와 같되 파일 시스템의 읽기 오류(없음은 제외)를 오류로 돌려준다. 깨진 파일(`Corrupt`)과 읽지 못한 파일을 가르는 곳이 쓴다.
    pub fn read_io(&self, path: &Path, label: &str) -> io::Result<Loaded> {
        let mut failure = None;
        for attempt in 0..READ_TRIES {
            match fs::read(path) {
                Ok(data) => return Ok(self.unseal(label, &data)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
                Err(e) => {
                    failure = Some(e);
                    if attempt + 1 < READ_TRIES {
                        std::thread::sleep(std::time::Duration::from_millis(40 * (attempt as u64 + 1)));
                    }
                }
            }
        }
        Err(failure.unwrap_or_else(|| io::Error::other("read failed")))
    }

    /// 암호화해서 소유자 전용 파일로 바꿔 쓴다. 메모리 전용 금고면 아무것도 쓰지 않고 false.
    pub fn write(&self, path: &Path, label: &str, plain: &[u8]) -> io::Result<bool> {
        // 키를 막 받아 옛 데이터를 합치는 중이면(`retry_held`) 합친 뒤에 쓴다
        if !self.persistent() || self.writes_held() {
            return Ok(false);
        }
        let sealed = self.seal(label, plain).ok_or_else(|| io::Error::other("encryption failed"))?;
        write_private(path, &sealed)?;
        Ok(true)
    }

    /// 기록 한 줄을 암호화한다(`TRV1:` + base64). 키가 없으면 None.
    pub fn seal_line(&self, label: &str, line: &str) -> Option<String> {
        let sealed = self.seal(label, line.as_bytes())?;
        Some(format!("{LINE_PREFIX}{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(sealed)))
    }

    /// 암호화한 기록 한 줄을 연다. 열리지 않으면 None.
    pub fn open_line(&self, label: &str, line: &str) -> Option<String> {
        let b64 = line.trim_end().strip_prefix(LINE_PREFIX)?;
        let sealed = base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64).ok()?;
        match self.unseal(label, &sealed) {
            Loaded::Opened(p) => String::from_utf8(p).ok(),
            _ => None,
        }
    }
}

/// 이 줄이 암호화한 기록 줄 모양인가(옛 평문 기록을 가려낼 때).
pub fn is_sealed_line(line: &str) -> bool {
    line.starts_with(LINE_PREFIX)
}

/// 소유자 전용 파일로 바꿔 쓴다: 같은 폴더의 숨김 임시 파일(0600, 새로 만들 때만)에 쓰고 이름을 바꾼다.
/// 실패하면 임시 파일을 지운다. 쓰다 끊기면 옛 파일이 남고, 남은 임시 파일은 다음 실행의 [`sweep_temp`]가 지운다.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", crate::util::new_id()));
    let result = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 폴더를 소유자 전용(0700)으로 만든다. 새로 만드는 폴더는 처음부터 0700이고, 이미 있던 폴더(옛 판이 0755로 만든 것)도 0700으로 고친다.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// 쓰다 끊긴 임시 파일을 지운다: 지금 판의 `.<이름>.<id>.tmp`와 옛 판의 `<이름>.tmp`(평문일 수 있다). 폴더 하나만 보고 아래로 내려가지 않는다.
pub fn sweep_temp(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// `tmutil addexclusion`이 다는 확장 속성의 이름과 값(문자열 "com.apple.backupd" 하나를 담은 이진 plist). 옛 판이 데이터 폴더에 달았던 것이다.
#[cfg(target_os = "macos")]
const BACKUP_ATTR: &std::ffi::CStr = c"com.apple.metadata:com_apple_backup_excludeItem";
#[cfg(target_os = "macos")]
const BACKUP_EXCLUDE_VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\x00\x00\x00\x00\x00\x00\x01\x01\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x1c";
/// 옛 판의 백업 제외를 푼 폴더에 한 번 남기는 표식(빈 파일). 이 표식이 있으면 사용자가 나중에 직접 단 제외를 다시 풀지 않는다.
const BACKUP_INCLUDED_MARK: &str = "backup-included.mark";

/// 폴더에 옛 판이 단 Time Machine 제외(`tmutil addexclusion`과 같은 확장 속성)가 있으면 푼다. 풀었으면 true.
/// 값이 옛 판이 단 것과 같을 때만 지운다(다른 값이나 속성이 없는 폴더는 건드리지 않는다). macOS가 아니면 아무것도 하지 않는다.
pub fn include_in_backup(path: &Path) -> io::Result<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let mut buf = [0u8; 128];
        // SAFETY: 경로·이름은 NUL로 끝나는 C 문자열이고, 버퍼는 길이와 함께 넘긴다.
        let n = unsafe { libc::getxattr(p.as_ptr(), BACKUP_ATTR.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            // 속성이 없다(ENOATTR)
            return if e.raw_os_error() == Some(libc::ENOATTR) { Ok(false) } else { Err(e) };
        }
        if &buf[..n as usize] != BACKUP_EXCLUDE_VALUE {
            return Ok(false);
        }
        // SAFETY: 위와 같다.
        if unsafe { libc::removexattr(p.as_ptr(), BACKUP_ATTR.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Ok(false)
    }
}

/// 옛 판이 Time Machine 백업에서 뺀 데이터 폴더(`dir`과 그 아래 `copies`)를 백업에 다시 넣는다. 데이터는 모두 암호문이라 백업해도 안전하고, 백업에서 되살릴 수 있어야 한다.
/// 폴더마다 한 번만 한다(표식 파일): 사용자가 나중에 직접 제외한 것은 다시 풀지 않는다. 풀린 폴더 수를 돌려준다.
pub fn restore_backup_inclusion(dir: &Path) -> usize {
    let mark = dir.join(BACKUP_INCLUDED_MARK);
    if fs::symlink_metadata(&mark).is_ok() {
        return 0;
    }
    let mut cleared = 0;
    let mut failed = false;
    for d in [dir.to_path_buf(), dir.join("copies")] {
        if !d.is_dir() {
            continue;
        }
        match include_in_backup(&d) {
            Ok(true) => cleared += 1,
            Ok(false) => {}
            Err(e) => {
                failed = true;
                crate::trace::log(format!("vault: could not clear a backup exclusion: {e}"));
            }
        }
    }
    // 풀지 못한 폴더가 있으면 표식을 남기지 않아 다음 실행에서 다시 한다
    if !failed {
        if let Err(e) = write_private(&mark, b"") {
            crate::trace::log(format!("vault: could not write the backup marker: {e}"));
        }
    }
    if cleared > 0 {
        crate::trace::log(format!("vault: {cleared} data folder(s) are included in Time Machine backups again"));
    }
    cleared
}

/// 데이터 폴더를 준비한다: 소유자 전용, 쓰다 끊긴 임시 파일 정리. Time Machine 백업에는 포함된다(내용은 모두 암호문이다).
pub fn prepare_dir(dir: &Path) -> io::Result<()> {
    private_dir(dir)?;
    sweep_temp(dir);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("trcore-vault-{tag}-{}", crate::util::new_id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn seal_and_unseal_round_trip_with_fresh_nonces() {
        let v = Vault::with_key(&[7; KEY_LEN]);
        let a = v.seal("session", b"hello marker-1234").unwrap();
        let b = v.seal("session", b"hello marker-1234").unwrap();
        assert_ne!(a, b, "every seal uses a new nonce");
        assert!(!a.windows(6).any(|w| w == b"marker"));
        assert_eq!(v.unseal("session", &a), Loaded::Opened(b"hello marker-1234".to_vec()));
        assert_eq!(a.len(), 4 + 24 + 17 + 16);
    }

    /// 다른 이름·다른 키·잘린 파일·바뀐 바이트는 모두 열리지 않고(패닉 없이) 깨진 것으로 나온다.
    #[test]
    fn tampered_moved_or_foreign_files_are_corrupt() {
        let v = Vault::with_key(&[1; KEY_LEN]);
        let sealed = v.seal("copy/a/t0", b"tile bytes").unwrap();
        assert_eq!(v.unseal("copy/b/t0", &sealed), Loaded::Corrupt);
        assert_eq!(Vault::with_key(&[2; KEY_LEN]).unseal("copy/a/t0", &sealed), Loaded::Corrupt);
        for cut in [4, 10, 28, 43, sealed.len() - 1] {
            assert_eq!(v.unseal("copy/a/t0", &sealed[..cut]), Loaded::Corrupt, "cut at {cut}");
        }
        for i in [5, 30, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[i] ^= 0x40;
            assert_eq!(v.unseal("copy/a/t0", &bad), Loaded::Corrupt, "flip at {i}");
        }
        assert_eq!(v.unseal("x", b"{\"plain\":1}"), Loaded::Legacy(b"{\"plain\":1}".to_vec()));
        assert_eq!(Vault::memory_only().unseal("copy/a/t0", &sealed), Loaded::Locked);
    }

    #[test]
    fn files_are_private_from_creation_and_hold_no_plaintext() {
        let dir = temp_dir("perm");
        let sub = dir.join("a/b");
        private_dir(&sub).unwrap();
        assert_eq!((mode(&dir.join("a")), mode(&sub)), (0o700, 0o700));
        // 옛 판이 0755로 만든 폴더도 고친다
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&sub).unwrap();
        assert_eq!(mode(&sub), 0o700);
        let v = Vault::with_key(&[3; KEY_LEN]);
        let f = sub.join("session.json");
        assert!(v.write(&f, "session", b"secret-marker-77").unwrap());
        assert_eq!(mode(&f), 0o600);
        let raw = fs::read(&f).unwrap();
        assert!(!raw.windows(13).any(|w| w == b"secret-marker"));
        assert_eq!(v.read(&f, "session"), Loaded::Opened(b"secret-marker-77".to_vec()));
        // 덮어써도 0600이고 임시 파일이 남지 않는다
        v.write(&f, "session", b"second").unwrap();
        assert_eq!(mode(&f), 0o600);
        assert_eq!(fs::read_dir(&sub).unwrap().count(), 1);
        assert_eq!(v.read(&sub.join("none"), "session"), Loaded::Missing);
        // 메모리 전용 금고는 아무것도 쓰지 않는다
        assert!(!Vault::memory_only().write(&sub.join("m.json"), "m", b"x").unwrap());
        assert!(!sub.join("m.json").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn leftover_temp_files_are_swept() {
        let dir = temp_dir("sweep");
        fs::write(dir.join("session.tmp"), b"{\"old plaintext\":1}").unwrap();
        fs::write(dir.join(".archive.json.abc.tmp"), b"x").unwrap();
        fs::write(dir.join("archive.json"), b"keep").unwrap();
        fs::create_dir(dir.join("copies.tmp")).unwrap();
        sweep_temp(&dir);
        let mut left: Vec<String> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["archive.json", "copies.tmp"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn log_lines_round_trip() {
        let v = Vault::with_key(&[4; KEY_LEN]);
        let line = v.seal_line("agent.log", "{\"url\":\"https://bank.example/secret\"}").unwrap();
        assert!(is_sealed_line(&line) && !line.contains("bank") && !line.contains('\n'));
        assert_eq!(v.open_line("agent.log", &line).as_deref(), Some("{\"url\":\"https://bank.example/secret\"}"));
        assert!(v.open_line("other", &line).is_none());
        assert!(v.open_line("agent.log", "{\"plain\":1}").is_none());
        assert!(Vault::memory_only().seal_line("agent.log", "x").is_none());
    }

    #[test]
    fn an_unavailable_key_gives_a_memory_only_vault() {
        let v = Vault::open(&Unavailable("keychain access denied"));
        assert!(!v.persistent());
        assert!(v.seal("x", b"y").is_none());
        assert!(Vault::default().persistent());
        // 기본 금고는 프로세스 안에서 같은 키다
        let sealed = Vault::default().seal("x", b"y").unwrap();
        assert_eq!(Vault::ephemeral().unseal("x", &sealed), Loaded::Opened(b"y".to_vec()));
    }

    /// 키체인이 처음에는 거부하고 두 번째에 열어 주는 흉내.
    struct Flaky(std::sync::atomic::AtomicUsize);

    impl KeyProvider for Flaky {
        fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
            match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Err(KeyError::new("keychain access denied")),
                _ => Ok(Zeroizing::new([9u8; KEY_LEN])),
            }
        }
    }

    /// 키를 못 받은 금고는 이유를 들고 있고, 다시 시도해 키를 받으면 같은 금고를 가진 모든 곳이 곧바로 디스크에 쓸 수 있다.
    #[test]
    fn a_vault_without_a_key_can_retry_and_then_writes() {
        let dir = temp_dir("retry");
        let p = Flaky(Default::default());
        let v = Vault::open(&p);
        let shared = v.clone();
        assert!(!v.persistent());
        assert_eq!(v.unavailable().map(|e| e.reason), Some("keychain access denied"));
        let f = dir.join("session.json");
        assert!(!shared.write(&f, "session", b"x").unwrap() && !f.exists(), "nothing is written while the key is missing");
        assert!(v.retry(&p), "the second ask opens the keychain");
        assert!(shared.persistent() && v.unavailable().is_none());
        assert!(shared.write(&f, "session", b"x").unwrap() && f.exists());
        assert_eq!(v.read(&f, "session"), Loaded::Opened(b"x".to_vec()));
        // 또 거부하면 실패하고 이유가 남는다
        let again = Vault::open(&Unavailable("locked"));
        assert!(!again.retry(&Unavailable("still locked")));
        assert_eq!(again.unavailable().map(|e| e.reason), Some("still locked"));
        let _ = fs::remove_dir_all(dir);
    }

    /// 늘 같은 키를 내주는 키체인 흉내(다른 모듈의 시험도 쓴다).
    pub(crate) struct FixedKey(pub [u8; KEY_LEN]);

    impl KeyProvider for FixedKey {
        fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
            Ok(Zeroizing::new(self.0))
        }
    }

    /// 키를 늦게 받아도 `retry_held`는 쓰기를 막아 둔다: 읽기는 되고 쓰기는 `release_writes` 전까지 아무것도 쓰지 않는다
    /// (옛 데이터를 합치기 전에 자동 저장이 디스크의 옛 파일을 덮어쓰지 못하게). `retry`는 예전처럼 곧바로 쓴다.
    #[test]
    fn a_held_retry_reads_but_writes_nothing_until_released() {
        let dir = temp_dir("held");
        let f = dir.join("session.json");
        let old = Vault::with_key(&[5; KEY_LEN]);
        assert!(old.write(&f, "session", b"old data").unwrap());

        let v = Vault::open(&Unavailable("denied"));
        assert!(v.retry_held(&FixedKey([5; KEY_LEN])));
        assert!(v.persistent() && v.writes_held());
        // 읽기는 곧바로 된다
        assert_eq!(v.read(&f, "session"), Loaded::Opened(b"old data".to_vec()));
        // 쓰기는 막혀 있다: 같은 금고를 가진 어느 곳이 써도 옛 파일이 그대로다
        assert!(!v.clone().write(&f, "session", b"autosave").unwrap());
        assert_eq!(v.read(&f, "session"), Loaded::Opened(b"old data".to_vec()), "a held vault must not overwrite the old file");
        assert!(v.release_writes() && !v.writes_held() && !v.release_writes());
        assert!(v.write(&f, "session", b"merged").unwrap());
        assert_eq!(v.read(&f, "session"), Loaded::Opened(b"merged".to_vec()));

        // 막지 않는 retry는 곧바로 쓴다
        let w = Vault::open(&Unavailable("denied"));
        assert!(w.retry(&FixedKey([5; KEY_LEN])) && !w.writes_held());
        assert!(w.write(&f, "session", b"now").unwrap());
        let _ = fs::remove_dir_all(dir);
    }

    /// 옛 판이 `tmutil addexclusion`과 같은 속성으로 단 제외를 시험에서 다시 만든다.
    #[cfg(target_os = "macos")]
    fn old_exclusion(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let r = unsafe { libc::setxattr(p.as_ptr(), BACKUP_ATTR.as_ptr(), BACKUP_EXCLUDE_VALUE.as_ptr().cast(), BACKUP_EXCLUDE_VALUE.len(), 0, 0) };
        assert_eq!(r, 0, "{}", io::Error::last_os_error());
    }

    /// 폴더에 Time Machine 제외 속성(`tmutil addexclusion`이 다는 것)이 있는가. (임시 폴더는 시스템이 따로 제외하므로 `tmutil isexcluded`로는 가릴 수 없다)
    #[cfg(target_os = "macos")]
    fn has_exclusion_attr(path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        unsafe { libc::getxattr(p.as_ptr(), BACKUP_ATTR.as_ptr(), std::ptr::null_mut(), 0, 0, 0) >= 0 }
    }

    /// `tmutil addexclusion`이 다는 속성 값이 이 파일의 값과 같다(옛 판의 제외가 `tmutil`에도 제외로 보인다).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_old_exclusion_value_is_what_tmutil_writes() {
        // 홈 아래 폴더는 시스템 기본 제외가 아니라서 `tmutil isexcluded`가 속성만 본다
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap();
        let dir = home.join(format!(".trcore-tm-check-{}", crate::util::new_id()));
        fs::create_dir_all(&dir).unwrap();
        let before = std::process::Command::new("tmutil").arg("isexcluded").arg(&dir).output().unwrap();
        old_exclusion(&dir);
        let after = std::process::Command::new("tmutil").arg("isexcluded").arg(&dir).output().unwrap();
        let (b, a) = (String::from_utf8_lossy(&before.stdout).into_owned(), String::from_utf8_lossy(&after.stdout).into_owned());
        let cleared = include_in_backup(&dir).unwrap();
        let end = std::process::Command::new("tmutil").arg("isexcluded").arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(b.contains("[Included]") && a.contains("[Excluded]") && cleared && String::from_utf8_lossy(&end.stdout).contains("[Included]"), "before {b} after {a} end {}", String::from_utf8_lossy(&end.stdout));
    }

    /// 데이터 폴더는 Time Machine 백업에 들어간다: 새 폴더에 제외를 달지 않고, 옛 판이 단 제외는 한 번 푼다.
    #[cfg(target_os = "macos")]
    #[test]
    fn data_folders_are_backed_up_and_the_old_exclusion_is_cleared_once() {
        let dir = temp_dir("tm");
        let copies = dir.join("copies");
        // 새로 준비한 폴더는 제외되지 않는다
        prepare_dir(&copies).unwrap();
        assert!(!has_exclusion_attr(&copies) && !has_exclusion_attr(&dir));
        // 옛 판이 단 제외
        old_exclusion(&dir);
        old_exclusion(&copies);
        assert!(has_exclusion_attr(&dir) && has_exclusion_attr(&copies));
        assert_eq!(restore_backup_inclusion(&dir), 2);
        assert!(!has_exclusion_attr(&dir) && !has_exclusion_attr(&copies));
        assert!(dir.join(BACKUP_INCLUDED_MARK).exists());
        // 두 번째부터는 건드리지 않는다: 사용자가 나중에 직접 제외한 폴더는 그대로다
        old_exclusion(&dir);
        assert_eq!(restore_backup_inclusion(&dir), 0);
        assert!(has_exclusion_attr(&dir));
        // 속성이 없거나 다른 값이면 지우지 않는다
        let other = temp_dir("tm-other");
        assert_eq!(include_in_backup(&other).unwrap(), false);
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(other);
    }

}
