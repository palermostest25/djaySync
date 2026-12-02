//! Secret storage. Tokens are never written to settings files.
//! * macOS: login Keychain (generic password items, service `djaySync`).
//! * Other platforms: in-memory only (development); Windows Credential
//!   Manager is a documented future boundary.

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("credential not found")]
    NotFound,
    #[error("secure credential storage is unavailable: {0}")]
    Unavailable(String),
}

pub trait CredentialStore: Send + Sync {
    fn get(&self, account: &str) -> Result<String, CredentialError>;
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError>;
    fn delete(&self, account: &str) -> Result<(), CredentialError>;
}

pub const SERVICE: &str = "com.djaysync.agent";

/// Process-lifetime store (tests, non-macOS development).
#[derive(Default)]
pub struct MemoryStore(std::sync::Mutex<std::collections::HashMap<String, String>>);

impl CredentialStore for MemoryStore {
    fn get(&self, account: &str) -> Result<String, CredentialError> {
        self.0
            .lock()
            .unwrap()
            .get(account)
            .cloned()
            .ok_or(CredentialError::NotFound)
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        self.0.lock().unwrap().insert(account.into(), secret.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub struct KeychainStore;

#[cfg(target_os = "macos")]
impl CredentialStore for KeychainStore {
    fn get(&self, account: &str) -> Result<String, CredentialError> {
        match security_framework::passwords::get_generic_password(SERVICE, account) {
            Ok(b) => String::from_utf8(b)
                .map_err(|_| CredentialError::Unavailable("invalid keychain item".into())),
            Err(e) if e.code() == -25300 => Err(CredentialError::NotFound), // errSecItemNotFound
            Err(e) => Err(CredentialError::Unavailable(e.to_string())),
        }
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        security_framework::passwords::set_generic_password(SERVICE, account, secret.as_bytes())
            .map_err(|e| CredentialError::Unavailable(e.to_string()))
    }
    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        match security_framework::passwords::delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == -25300 => Ok(()),
            Err(e) => Err(CredentialError::Unavailable(e.to_string())),
        }
    }
}

/// Windows Credential Manager (generic credentials, target `djaySync:<account>`).
#[cfg(windows)]
pub struct WindowsStore;

#[cfg(windows)]
impl CredentialStore for WindowsStore {
    fn get(&self, account: &str) -> Result<String, CredentialError> {
        let e = keyring::Entry::new(SERVICE, account)
            .map_err(|e| CredentialError::Unavailable(e.to_string()))?;
        match e.get_password() {
            Ok(s) => Ok(s),
            Err(keyring::Error::NoEntry) => Err(CredentialError::NotFound),
            Err(e) => Err(CredentialError::Unavailable(e.to_string())),
        }
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), CredentialError> {
        keyring::Entry::new(SERVICE, account)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| CredentialError::Unavailable(e.to_string()))
    }
    fn delete(&self, account: &str) -> Result<(), CredentialError> {
        let e = keyring::Entry::new(SERVICE, account)
            .map_err(|e| CredentialError::Unavailable(e.to_string()))?;
        match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(CredentialError::Unavailable(e.to_string())),
        }
    }
}

/// The platform's secure store.
pub fn system_store() -> Box<dyn CredentialStore> {
    #[cfg(target_os = "macos")]
    {
        Box::new(KeychainStore)
    }
    #[cfg(windows)]
    {
        Box::new(WindowsStore)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Box::new(MemoryStore::default())
    }
}
