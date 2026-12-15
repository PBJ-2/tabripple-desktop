//! One slot per local profile. Keychain operations never fall back to plaintext.
use anyhow::Result;

pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>>;
    fn replace(&self, bytes: &[u8]) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

#[derive(Default)]
pub struct MemoryStore(std::sync::Mutex<Option<Vec<u8>>>);
impl SecretStore for MemoryStore {
    fn load(&self) -> Result<Option<Vec<u8>>> { Ok(self.0.lock().unwrap().clone()) }
    fn replace(&self, bytes: &[u8]) -> Result<()> { *self.0.lock().unwrap() = Some(bytes.to_vec()); Ok(()) }
    fn clear(&self) -> Result<()> { *self.0.lock().unwrap() = None; Ok(()) }
}

#[cfg(all(feature = "keychain", target_os = "macos"))]
mod mac {
    use super::*;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};
    const SERVICE: &str = "com.tabripple.desktop.sync.v2";
    pub struct KeychainStore(pub String);
    impl SecretStore for KeychainStore {
        fn load(&self) -> Result<Option<Vec<u8>>> {
            match get_generic_password(SERVICE, &self.0) {
                Ok(v) => Ok(Some(v)), Err(e) if e.code() == -25300 => Ok(None), Err(e) => Err(e.into()),
            }
        }
        fn replace(&self, bytes: &[u8]) -> Result<()> { Ok(set_generic_password(SERVICE, &self.0, bytes)?) }
        fn clear(&self) -> Result<()> {
            match delete_generic_password(SERVICE, &self.0) {
                Ok(()) => Ok(()), Err(e) if e.code() == -25300 => Ok(()), Err(e) => Err(e.into()),
            }
        }
    }
}
#[cfg(all(feature = "keychain", target_os = "macos"))]
pub use mac::KeychainStore;
