use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::error::{CollectorError, CollectorResult};

const SERVICE_NAME: &str = "TokenVane";
const LEGACY_SERVICE_NAME: &str = "TokenTracker";

/// Abstraction over OS native credential storage (Windows Credential Manager / macOS Keychain)
/// and an in-memory stub for automated tests.
pub trait CredentialManager: Send + Sync {
    fn set_api_key(&self, provider_id: &str, api_key: &str) -> CollectorResult<()>;
    fn get_api_key(&self, provider_id: &str) -> CollectorResult<Option<String>>;
    fn delete_api_key(&self, provider_id: &str) -> CollectorResult<()>;
    fn has_api_key(&self, provider_id: &str) -> CollectorResult<bool>;
}

/// OS native keyring backed by Windows Credential Manager on Windows.
#[derive(Debug, Default, Clone)]
pub struct OsKeyringStore;

impl OsKeyringStore {
    pub fn new() -> Self {
        Self
    }

    fn entry(provider_id: &str) -> CollectorResult<keyring::Entry> {
        keyring::Entry::new(SERVICE_NAME, provider_id)
            .map_err(|e| CollectorError::Credential(format!("Failed to initialize keyring entry: {e}")))
    }

    /// Stops at the first entry that cannot be deleted.
    fn delete_entries(entries: &[keyring::Entry]) -> CollectorResult<()> {
        for entry in entries {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    return Err(CollectorError::Credential(format!(
                        "Failed to delete API key from OS keyring: {e}"
                    )))
                }
            }
        }
        Ok(())
    }
}

impl CredentialManager for OsKeyringStore {
    fn set_api_key(&self, provider_id: &str, api_key: &str) -> CollectorResult<()> {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Err(CollectorError::Credential(
                "API key must not be empty".to_string(),
            ));
        }
        let entry = Self::entry(provider_id)?;
        entry
            .set_password(trimmed)
            .map_err(|e| CollectorError::Credential(format!("Failed to save API key to OS keyring: {e}")))
    }

    fn get_api_key(&self, provider_id: &str) -> CollectorResult<Option<String>> {
        let entry = Self::entry(provider_id)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => {
                if let Ok(legacy_entry) = keyring::Entry::new(LEGACY_SERVICE_NAME, provider_id) {
                    if let Ok(secret) = legacy_entry.get_password() {
                        let _ = entry.set_password(&secret);
                        return Ok(Some(secret));
                    }
                }
                Ok(None)
            }
            Err(e) => Err(CollectorError::Credential(format!(
                "Failed to read API key from OS keyring: {e}"
            ))),
        }
    }

    fn delete_api_key(&self, provider_id: &str) -> CollectorResult<()> {
        // The legacy entry goes first; otherwise the next read would bring the secret back.
        let legacy = keyring::Entry::new(LEGACY_SERVICE_NAME, provider_id)
            .map_err(|e| CollectorError::Credential(format!("Failed to initialize keyring entry: {e}")))?;
        Self::delete_entries(&[legacy, Self::entry(provider_id)?])
    }

    fn has_api_key(&self, provider_id: &str) -> CollectorResult<bool> {
        Ok(self.get_api_key(provider_id)?.is_some())
    }
}

/// Thread-safe in-memory credential store for deterministic integration tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryCredentialStore {
    inner: Arc<RwLock<HashMap<String, String>>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialManager for MemoryCredentialStore {
    fn set_api_key(&self, provider_id: &str, api_key: &str) -> CollectorResult<()> {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Err(CollectorError::Credential(
                "API key must not be empty".to_string(),
            ));
        }
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CollectorError::Credential("Credential lock poisoned".to_string()))?;
        guard.insert(provider_id.to_string(), trimmed.to_string());
        Ok(())
    }

    fn get_api_key(&self, provider_id: &str) -> CollectorResult<Option<String>> {
        let guard = self
            .inner
            .read()
            .map_err(|_| CollectorError::Credential("Credential lock poisoned".to_string()))?;
        Ok(guard.get(provider_id).cloned())
    }

    fn delete_api_key(&self, provider_id: &str) -> CollectorResult<()> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CollectorError::Credential("Credential lock poisoned".to_string()))?;
        guard.remove(provider_id);
        Ok(())
    }

    fn has_api_key(&self, provider_id: &str) -> CollectorResult<bool> {
        let guard = self
            .inner
            .read()
            .map_err(|_| CollectorError::Credential("Credential lock poisoned".to_string()))?;
        Ok(guard.contains_key(provider_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without the platform's keyring feature the crate silently falls back to an in-memory mock
    /// that loses every API key. Inspects the backend only; never touches the real store.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn os_keyring_backend_is_persistent() {
        use keyring::credential::CredentialPersistence;
        assert!(matches!(
            keyring::default::default_credential_builder().persistence(),
            CredentialPersistence::UntilDelete
        ));
    }

    #[test]
    fn deleting_covers_the_legacy_entry_and_stops_at_failures() {
        use keyring::mock::MockCredential;
        let entry = || {
            let entry = keyring::Entry::new_with_credential(Box::new(MockCredential::default()));
            entry.set_password("secret").expect("set");
            entry
        };
        let entries = [entry(), entry()];
        let mock: &MockCredential = entries[0].get_credential().downcast_ref().expect("mock");
        mock.set_error(keyring::Error::Invalid("denied".to_string(), "test".to_string()));
        OsKeyringStore::delete_entries(&entries).expect_err("denied");
        assert_eq!(entries[1].get_password().expect("still there"), "secret");
        // A retry succeeds, also with an entry that is gone already.
        for _ in 0..2 {
            OsKeyringStore::delete_entries(&entries).expect("retry");
            assert!(entries.iter().all(|e| matches!(e.get_password(), Err(keyring::Error::NoEntry))));
        }
    }

    #[test]
    fn memory_credential_store_lifecycle() {
        let store = MemoryCredentialStore::new();
        assert!(!store.has_api_key("claude_code").expect("check"));
        store
            .set_api_key("claude_code", "sk-ant-admin-test-123")
            .expect("set");
        assert!(store.has_api_key("claude_code").expect("has"));
        assert_eq!(
            store.get_api_key("claude_code").expect("get").as_deref(),
            Some("sk-ant-admin-test-123")
        );
        store.delete_api_key("claude_code").expect("del");
        assert!(!store.has_api_key("claude_code").expect("absent"));
    }
}
