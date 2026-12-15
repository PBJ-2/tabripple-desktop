//! macOS 키체인에 둔 데이터 키(`vault`의 [`KeyProvider`])와 설정 잠금 기록(`seal`의 [`LedgerStore`]).
//!
//! - 먼저 데이터 보호 키체인(`kSecUseDataProtectionKeychain`)에 `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, 동기화 안 함으로 둔다:
//!   이 기기에서 잠금이 풀려 있을 때만 읽히고 iCloud 키체인으로 넘어가지 않는다. 이 키체인은 키체인 접근 그룹 권한(entitlement)이 있는 서명이 필요하다.
//! - 그런 서명이 없으면(ad-hoc 서명 개발 빌드 등, `errSecMissingEntitlement`) 로그인 키체인의 일반 암호 항목으로 둔다. 이 항목은 만든 앱만
//!   묻지 않고 읽을 수 있고(다른 앱은 사용자 허락 창을 거친다) iCloud로 동기화되지 않는다. 접근 시점(`WhenUnlocked…`) 속성은 이 키체인에서 쓰이지 않는다.
//! - 항목이 없으면 새 키를 만든다. 항목은 있는데 읽지 못하면(거부·잠김·취소) 새로 만들지 않고 오류를 돌려준다: 금고는 메모리 전용이 되고 옛 파일은 그대로 남는다.
//! - 설정 잠금 기록(`settings-ledger-v1`)은 키가 아니라 사용자가 마지막으로 정한 AI 설정·허락 목록의 기준 값(작은 JSON)이다. 같은 키체인 규칙으로 두고,
//!   항목이 없으면 `None`, 있는데 읽지 못하면 오류(없는 것으로 보고 새로 만들지 않는다)를 돌려준다. 앱이 저장할 때마다 같은 항목을 덮어쓴다.
//!
//! 이 모듈의 함수는 사용자의 키체인을 실제로 읽고 쓰며, 서명이 바뀐 빌드에서는 시스템 허락 창이 뜰 수 있다(항목마다 한 번씩). 자동 시험은 이 모듈을 부르지 않는다.
use crate::seal::LedgerStore;
use crate::vault::{KEY_LEN, KeyBytes, KeyError, KeyProvider, random_key};
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::passwords::{PasswordOptions, generic_password, set_generic_password_options};
use std::sync::Mutex;
use zeroize::Zeroizing;

const SERVICE: &str = "TabRipple Desktop";
const ACCOUNT: &str = "data-key-v1";
const LABEL: &str = "TabRipple Desktop data key";
const LEDGER_ACCOUNT: &str = "settings-ledger-v1";
const LEDGER_LABEL: &str = "TabRipple Desktop settings record";

const ERR_ITEM_NOT_FOUND: i32 = -25300;
const ERR_MISSING_ENTITLEMENT: i32 = -34018;

pub struct MacKeychain;

/// 구글 API 키(세이프 브라우징 전용으로 제한한 키)를 둔 로그인 키체인 항목. 사용자가 직접 넣어 둔 것이고 앱은 읽기만 한다.
const GOOGLE_API_KEY_SERVICE: &str = "TabRipple Desktop Google API key";
const GOOGLE_API_KEY_ACCOUNT: &str = "google_api_key";

/// 키체인에서 구글 API 키를 읽는다. 항목이 없거나 읽지 못하면(허락 거부·키체인 잠김·비어 있음) `None`이고, 이유도 남기지 않는다(키 값은 어디에도 쓰지 않는다).
/// 호출하면 서명이 바뀐 빌드에서는 시스템 허락 창이 뜰 수 있다.
pub fn read_google_api_key() -> Option<zeroize::Zeroizing<String>> {
    let bytes = security_framework::passwords::get_generic_password(GOOGLE_API_KEY_SERVICE, GOOGLE_API_KEY_ACCOUNT).ok()?;
    let bytes = Zeroizing::new(bytes);
    let text = std::str::from_utf8(&bytes).ok()?.trim();
    // 키 값의 모양(영문·숫자·`-`·`_`)만 받는다: 엉뚱한 값을 환경 변수로 내보내지 않는다
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| Zeroizing::new(text.to_string()))
}

/// 설정 잠금 기록(`seal::Sealer`)을 키체인 항목 하나에 둔다.
#[derive(Default)]
pub struct MacLedger {
    place: Mutex<Place>,
}

/// 기록 항목이 있는 키체인(읽어 보고 안다).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Place {
    #[default]
    Unknown,
    /// 데이터 보호 키체인.
    Protected,
    /// 로그인 키체인.
    Legacy,
    /// 아직 없다.
    Absent,
}

fn options(account: &str, protected: bool) -> PasswordOptions {
    let mut o = PasswordOptions::new_generic_password(SERVICE, account);
    if protected {
        o.use_protected_keychain();
        o.set_access_synchronized(Some(false));
    }
    o
}

fn to_key(bytes: Vec<u8>) -> Result<KeyBytes, KeyError> {
    let bytes = Zeroizing::new(bytes);
    let arr: [u8; KEY_LEN] = bytes.as_slice().try_into().map_err(|_| KeyError::new("the keychain item is not a TabRipple key"))?;
    Ok(Zeroizing::new(arr))
}

fn os_error(reason: &'static str, e: security_framework::base::Error) -> KeyError {
    KeyError { reason, code: Some(e.code()) }
}

/// 데이터 보호 키체인에 새 항목으로 넣는다.
fn add_protected(account: &str, label: &str, key: &[u8]) -> Result<(), security_framework::base::Error> {
    let mut o = options(account, true);
    let access = SecAccessControl::create_with_protection(Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly), 0)?;
    o.set_access_control(access);
    o.set_label(label);
    set_generic_password_options(key, o)
}

fn add_legacy(account: &str, label: &str, key: &[u8]) -> Result<(), security_framework::base::Error> {
    let mut o = options(account, false);
    o.set_label(label);
    set_generic_password_options(key, o)
}

/// 로그인 키체인 항목: 있으면 읽고, 없으면 만든다. 두 번째 값은 이번에 새로 만들었는가.
fn legacy(account: &str, label: &str) -> Result<(KeyBytes, bool), KeyError> {
    match generic_password(options(account, false)) {
        Ok(b) => Ok((to_key(b)?, false)),
        Err(e) if e.code() == ERR_ITEM_NOT_FOUND => {
            let key = random_key()?;
            add_legacy(account, label, key.as_ref()).map_err(|e| os_error("could not store a new key in the login keychain", e))?;
            Ok((key, true))
        }
        Err(e) => Err(os_error("the login keychain did not give the key", e)),
    }
}

/// 항목(계정)의 키를 받는다: 읽고, 없으면 만든다. 두 번째 값은 이번에 새로 만들었는가(다른 키체인에서 옮겨 온 것은 새로 만든 것이 아니다).
fn load_or_create(account: &str, label: &str) -> Result<(KeyBytes, bool), KeyError> {
    match generic_password(options(account, true)) {
        Ok(b) => Ok((to_key(b)?, false)),
        Err(e) if e.code() == ERR_MISSING_ENTITLEMENT => legacy(account, label),
        Err(e) if e.code() == ERR_ITEM_NOT_FOUND => {
            // 서명이 바뀌어 데이터 보호 키체인을 쓰게 된 빌드: 로그인 키체인에 있던 키가 있으면 옮겨 와 옛 파일을 계속 연다
            let (key, fresh) = match generic_password(options(account, false)) {
                Ok(b) => (to_key(b)?, false),
                Err(e) if e.code() == ERR_ITEM_NOT_FOUND => (random_key()?, true),
                Err(e) => return Err(os_error("the login keychain did not give the earlier key", e)),
            };
            match add_protected(account, label, key.as_ref()) {
                Ok(()) => Ok((key, fresh)),
                Err(e) if e.code() == ERR_MISSING_ENTITLEMENT => legacy(account, label),
                Err(e) => Err(os_error("could not store a new key in the keychain", e)),
            }
        }
        Err(e) => Err(os_error("the keychain did not give the key", e)),
    }
}

impl KeyProvider for MacKeychain {
    fn load_or_create(&self) -> Result<KeyBytes, KeyError> {
        load_or_create(ACCOUNT, LABEL).map(|(key, _)| key)
    }
}

impl MacLedger {
    pub fn new() -> MacLedger {
        MacLedger::default()
    }

    /// 로그인 키체인의 기록을 읽는다(없으면 None).
    fn read_legacy(&self) -> Result<Option<Vec<u8>>, KeyError> {
        match generic_password(options(LEDGER_ACCOUNT, false)) {
            Ok(b) => {
                *self.place.lock().unwrap() = Place::Legacy;
                Ok(Some(b))
            }
            Err(e) if e.code() == ERR_ITEM_NOT_FOUND => {
                *self.place.lock().unwrap() = Place::Absent;
                Ok(None)
            }
            Err(e) => Err(os_error("the login keychain did not give the settings record", e)),
        }
    }
}

impl LedgerStore for MacLedger {
    fn load(&self) -> Result<Option<Vec<u8>>, KeyError> {
        match generic_password(options(LEDGER_ACCOUNT, true)) {
            Ok(b) => {
                *self.place.lock().unwrap() = Place::Protected;
                Ok(Some(b))
            }
            // 데이터 보호 키체인을 못 쓰거나 거기에 없으면 로그인 키체인을 본다
            Err(e) if e.code() == ERR_MISSING_ENTITLEMENT || e.code() == ERR_ITEM_NOT_FOUND => self.read_legacy(),
            Err(e) => Err(os_error("the keychain did not give the settings record", e)),
        }
    }

    fn save(&self, bytes: &[u8]) -> Result<(), KeyError> {
        let mut place = self.place.lock().unwrap();
        match *place {
            // 이미 있는 항목은 값만 덮어쓴다(접근 설정은 처음 만들 때 정한 그대로)
            Place::Protected => set_generic_password_options(bytes, options(LEDGER_ACCOUNT, true)).map_err(|e| os_error("could not update the settings record in the keychain", e)),
            Place::Legacy => set_generic_password_options(bytes, options(LEDGER_ACCOUNT, false)).map_err(|e| os_error("could not update the settings record in the login keychain", e)),
            Place::Unknown | Place::Absent => match add_protected(LEDGER_ACCOUNT, LEDGER_LABEL, bytes) {
                Ok(()) => {
                    *place = Place::Protected;
                    Ok(())
                }
                Err(e) if e.code() == ERR_MISSING_ENTITLEMENT => {
                    add_legacy(LEDGER_ACCOUNT, LEDGER_LABEL, bytes).map_err(|e| os_error("could not store the settings record in the login keychain", e))?;
                    *place = Place::Legacy;
                    Ok(())
                }
                Err(e) => Err(os_error("could not store the settings record in the keychain", e)),
            },
        }
    }
}
