//! Chat credentials are write-only outside the backend, in separate vault entries.
use std::sync::Arc;
pub(super) const YOUTUBE_ACCOUNT: &str = "audience-youtube-api-v1";
pub(super) const ACCOUNT: &str = "audience-tiktok-euler-v1";
const ERROR: &str =
    "Could not access the saved TikTok chat key. Check Windows Credential Manager and try again.";
pub(super) trait Store: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, key: &str) -> Result<(), String>;
    fn remove(&self) -> Result<(), String>;
}
/// Serialises key writes, so withdrawing a rejected key never undoes a newer key or a removal.
/// Every method blocks on Credential Manager; call them off the async runtime.
pub(super) struct Keys {
    store: Arc<dyn Store>,
    generation: std::sync::Mutex<u64>,
}
/// Restores the key a replacement overwrote when the provider rejects it.
pub(super) struct Undo {
    keys: Arc<Keys>,
    previous: Option<String>,
    generation: u64,
}
impl Keys {
    pub fn new(store: Arc<dyn Store>) -> Arc<Self> {
        Arc::new(Self {
            store,
            generation: std::sync::Mutex::new(0),
        })
    }
    pub fn load(&self) -> Result<Option<String>, String> {
        self.store.load()
    }
    /// Saves `key`, returning how to undo it. Saving the key already stored changes nothing.
    pub fn replace(self: &Arc<Self>, key: &str) -> Result<Option<Undo>, String> {
        let mut generation = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        let previous = self.store.load()?;
        if previous.as_deref() == Some(key) {
            return Ok(None);
        }
        self.store.save(key)?;
        *generation += 1;
        Ok(Some(Undo {
            keys: self.clone(),
            previous,
            generation: *generation,
        }))
    }
    pub fn remove(&self) -> Result<(), String> {
        let mut generation = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        self.store.remove()?;
        *generation += 1;
        Ok(())
    }
}
impl Undo {
    /// Returns whether a saved key remains afterwards.
    pub fn run(self) -> bool {
        let mut generation = self
            .keys
            .generation
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *generation != self.generation {
            return true;
        }
        let restored = match &self.previous {
            Some(key) => self.keys.store.save(key),
            None => self.keys.store.remove(),
        };
        *generation += 1;
        if restored.is_err() {
            tracing::warn!("could not restore the previous chat key");
            return true;
        }
        self.previous.is_some()
    }
}
pub(super) struct Credentials {
    account: String,
    error: &'static str,
}
impl Default for Credentials {
    fn default() -> Self {
        Self {
            account: ACCOUNT.into(),
            error: ERROR,
        }
    }
}
impl Credentials {
    pub fn youtube() -> Self {
        Self {
            account: YOUTUBE_ACCOUNT.into(),
            error: "Could not access the saved YouTube API key. Check Windows Credential Manager and try again.",
        }
    }
}
impl Store for Credentials {
    fn load(&self) -> Result<Option<String>, String> {
        match keyring::Entry::new(crate::flavour::APP_NAME, &self.account)
            .map_err(|_| self.error)?
            .get_password()
        {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(self.error.into()),
        }
    }
    fn save(&self, key: &str) -> Result<(), String> {
        keyring::Entry::new(crate::flavour::APP_NAME, &self.account)
            .map_err(|_| self.error)?
            .set_password(key)
            .map_err(|_| self.error.into())
    }
    fn remove(&self) -> Result<(), String> {
        match keyring::Entry::new(crate::flavour::APP_NAME, &self.account)
            .map_err(|_| self.error)?
            .delete_credential()
        {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(self.error.into()),
        }
    }
}
#[cfg(test)]
#[derive(Default)]
pub(super) struct MemoryStore {
    pub value: std::sync::Mutex<Option<String>>,
    pub fail: std::sync::atomic::AtomicBool,
    pub fail_load: std::sync::atomic::AtomicBool,
}
#[cfg(test)]
impl Store for MemoryStore {
    fn load(&self) -> Result<Option<String>, String> {
        if self.fail_load.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ERROR.into());
        }
        Ok(self.value.lock().unwrap().clone())
    }
    fn save(&self, key: &str) -> Result<(), String> {
        if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ERROR.into());
        }
        *self.value.lock().unwrap() = Some(key.into());
        Ok(())
    }
    fn remove(&self) -> Result<(), String> {
        if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ERROR.into());
        }
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}

// unit: key storage faked in memory; the real store is Windows Credential Manager.
#[cfg(test)]
mod undo_tests {
    use super::*;
    fn value(store: &MemoryStore) -> Option<String> {
        store.value.lock().unwrap().clone()
    }
    #[test]
    fn youtube_and_euler_credentials_have_distinct_accounts_and_errors() {
        let youtube = Credentials::youtube();
        let euler = Credentials::default();
        assert_ne!(youtube.account, euler.account);
        assert!(youtube.error.contains("YouTube"));
        assert!(euler.error.contains("TikTok"));
    }
    #[test]
    fn undo_restores_the_overwritten_key_or_removes_a_first_key() {
        let store = Arc::new(MemoryStore::default());
        let keys = Keys::new(store.clone());
        keys.replace("working").unwrap().unwrap();
        let undo = keys.replace("mistyped").unwrap().unwrap();
        assert_eq!(value(&store).as_deref(), Some("mistyped"));
        assert!(undo.run());
        assert_eq!(value(&store).as_deref(), Some("working"));
        keys.remove().unwrap();
        let first = keys.replace("mistyped").unwrap().unwrap();
        assert!(!first.run());
        assert_eq!(value(&store), None);
        assert!(keys.replace("same").unwrap().is_some());
        assert!(
            keys.replace("same").unwrap().is_none(),
            "an unchanged key is not rewritten"
        );
    }
    #[test]
    fn undo_never_overrides_a_newer_key_or_a_removal() {
        let store = Arc::new(MemoryStore::default());
        let keys = Keys::new(store.clone());
        keys.replace("working").unwrap();
        let stale = keys.replace("mistyped").unwrap().unwrap();
        keys.replace("newer").unwrap();
        assert!(stale.run());
        assert_eq!(value(&store).as_deref(), Some("newer"));
        let stale = keys.replace("mistyped").unwrap().unwrap();
        keys.remove().unwrap();
        stale.run();
        assert_eq!(value(&store), None, "a removed key never comes back");
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Explicit local acceptance: creates and removes only a randomly named test Credential Manager entry"]
    fn windows_chat_keys_round_trip_is_private_and_removable() {
        for base in [Credentials::default(), Credentials::youtube()] {
            let store = Credentials {
                account: format!(
                    "test-{}-{}",
                    base.account,
                    streamshift_relay::gen_publish_token()
                ),
                error: base.error,
            };
            struct Cleanup<'a>(&'a Credentials);
            impl Drop for Cleanup<'_> {
                fn drop(&mut self) {
                    let _ = self.0.remove();
                }
            }
            let _cleanup = Cleanup(&store);
            assert!(store.load().unwrap().is_none());
            store
                .save("synthetic-euler-key-never-sent-to-a-provider")
                .unwrap();
            assert_eq!(
                Credentials {
                    account: store.account.clone(),
                    error: store.error
                }
                .load()
                .unwrap()
                .as_deref(),
                Some("synthetic-euler-key-never-sent-to-a-provider")
            );
            store.remove().unwrap();
            assert!(store.load().unwrap().is_none());
        }
    }
}
