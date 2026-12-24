//! Store outputs in two Credential Manager banks. A single manifest switches a whole list.
use crate::{assign_destination_identity, cred, Destination, MAX_TARGETS};

const MANIFEST: &str = "destinations-active-v2";
const LEGACY: &str = "destination-";
pub(crate) const UNAVAILABLE: &str = "Could not read saved outputs. Restart Mora and try again.";

/// Every account an output list has been saved under.
pub(crate) fn accounts() -> Vec<String> {
    let mut accounts = vec![MANIFEST.to_owned()];
    for prefix in [LEGACY, Bank::A.key(), Bank::B.key()] {
        accounts.extend((0..MAX_TARGETS).map(|slot| format!("{prefix}{slot}")));
    }
    accounts
}

/// Windows keeps at most 2,560 bytes of UTF-16 in one credential, which holds one output.
pub(crate) fn fits(destination: &Destination) -> bool {
    serde_json::to_string(destination).is_ok_and(|value| value.encode_utf16().count() * 2 <= 2_560)
}

trait Credentials {
    fn read(&self, name: &str) -> Result<Option<String>, String>;
    fn write(&self, name: &str, value: &str) -> Result<(), String>;
    fn delete(&self, name: &str) -> Result<(), String>;
}

struct WindowsCredentials;
impl Credentials for WindowsCredentials {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        match cred(name)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }
    fn write(&self, name: &str, value: &str) -> Result<(), String> {
        cred(name)?
            .set_password(value)
            .map_err(|error| error.to_string())
    }
    fn delete(&self, name: &str) -> Result<(), String> {
        match cred(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[derive(Clone, Copy)]
enum Bank {
    A,
    B,
}
impl Bank {
    fn key(self) -> &'static str {
        match self {
            Self::A => "destination-v2-a-",
            Self::B => "destination-v2-b-",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

fn read(store: &impl Credentials) -> Result<(Option<Bank>, Vec<Destination>), String> {
    let manifest = store.read(MANIFEST)?;
    let commit = if let Some(manifest) = manifest {
        let (bank, len) = manifest.split_once(':').ok_or(UNAVAILABLE)?;
        let bank = match bank {
            "a" => Bank::A,
            "b" => Bank::B,
            _ => return Err(UNAVAILABLE.into()),
        };
        let len = len
            .parse::<usize>()
            .ok()
            .filter(|len| *len <= MAX_TARGETS)
            .ok_or(UNAVAILABLE)?;
        Some((bank, len))
    } else {
        None
    };
    let (prefix, len) = commit.map_or((LEGACY, MAX_TARGETS), |(bank, len)| (bank.key(), len));
    let mut list = Vec::with_capacity(len);
    for index in 0..len {
        match store.read(&format!("{prefix}{index}"))? {
            Some(value) => list.push(serde_json::from_str(&value).map_err(|_| UNAVAILABLE)?),
            None if commit.is_none() => {}
            None => return Err(UNAVAILABLE.into()),
        }
    }
    Ok((commit.map(|(bank, _)| bank), list))
}

fn save(store: &impl Credentials, list: &[Destination]) -> Result<(), String> {
    if list.len() > MAX_TARGETS {
        return Err("Too many saved outputs.".into());
    }
    // Recheck the entire committed generation before any write. An inaccessible slot
    // must stay intact even if the live configuration is still available in memory.
    let (active, _) = read(store)?;
    let next = active.map_or(Bank::A, Bank::other);
    for (index, destination) in list.iter().enumerate() {
        let value =
            serde_json::to_string(destination).map_err(|_| "Could not encode the saved output.")?;
        store.write(&format!("{}{index}", next.key()), &value)?;
    }
    store.write(MANIFEST, &format!("{}:{}", next.name(), list.len()))?;
    // These slots are unreachable after commit. Clear obsolete keys, including old
    // migration slots, without treating a cleanup failure as an uncommitted edit.
    for prefix in [LEGACY, next.other().key()] {
        for index in 0..MAX_TARGETS {
            if store.delete(&format!("{prefix}{index}")).is_err() {
                tracing::warn!(
                    index,
                    "could not remove an obsolete saved output credential"
                );
            }
        }
    }
    for index in list.len()..MAX_TARGETS {
        if store.delete(&format!("{}{index}", next.key())).is_err() {
            tracing::warn!(index, "could not remove an unused saved output credential");
        }
    }
    Ok(())
}

pub(crate) fn load() -> Result<(Vec<Destination>, bool, bool), String> {
    let (bank, stored) = read(&WindowsCredentials)?;
    let mut list = Vec::with_capacity(stored.len());
    let mut assigned_ids = false;
    for mut destination in stored {
        assigned_ids |= assign_destination_identity(&mut destination, &list);
        list.push(destination);
    }
    Ok((list, assigned_ids, bank.is_none()))
}

pub(crate) fn persist(list: &[Destination]) -> Result<(), String> {
    save(&WindowsCredentials, list)
}

// unit: interrupted and partial writes injected at the store; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashMap};

    #[derive(Default)]
    struct Fake {
        values: RefCell<HashMap<String, String>>,
        unreadable: RefCell<String>,
        unwritable: RefCell<String>,
    }
    impl Credentials for Fake {
        fn read(&self, key: &str) -> Result<Option<String>, String> {
            if *self.unreadable.borrow() == key {
                return Err(UNAVAILABLE.into());
            }
            Ok(self.values.borrow().get(key).cloned())
        }
        fn write(&self, key: &str, value: &str) -> Result<(), String> {
            if *self.unwritable.borrow() == key {
                return Err("write failed".into());
            }
            self.values.borrow_mut().insert(key.into(), value.into());
            Ok(())
        }
        fn delete(&self, key: &str) -> Result<(), String> {
            self.values.borrow_mut().remove(key);
            Ok(())
        }
    }
    fn dest(name: &str) -> Destination {
        Destination {
            name: name.into(),
            id: name.into(),
            url: format!("rtmp://example.invalid/live/{name}"),
            enabled: true,
            orientation: "landscape".into(),
            tiktok: None,
        }
    }

    #[test]
    fn unreadable_legacy_output_cannot_be_replaced() {
        let store = Fake::default();
        store
            .write(
                "destination-1",
                &serde_json::to_string(&dest("kept")).unwrap(),
            )
            .unwrap();
        *store.unreadable.borrow_mut() = "destination-1".into();
        assert!(read(&store).is_err());
        assert!(save(&store, &[dest("new")]).is_err());
        store.unreadable.borrow_mut().clear();
        assert_eq!(read(&store).unwrap().1[0].name, "kept");
        assert!(store.read(MANIFEST).unwrap().is_none());
    }

    #[test]
    fn interrupted_edits_and_removals_keep_the_committed_generation() {
        let store = Fake::default();
        save(&store, &[dest("old"), dest("kept")]).unwrap();
        for key in ["destination-v2-b-1", MANIFEST] {
            *store.unwritable.borrow_mut() = key.into();
            assert!(save(&store, &[dest("new"), dest("other")]).is_err());
            assert_eq!(read(&store).unwrap().1[0].name, "old");
        }
        assert!(save(&store, &[]).is_err());
        store.unwritable.borrow_mut().clear();
        save(&store, &[]).unwrap();
        assert!(read(&store).unwrap().1.is_empty());
        assert!(store.read("destination-v2-a-0").unwrap().is_none());
    }

    #[test]
    fn every_partial_write_preserves_all_eight_outputs_until_manifest_commit() {
        let original: Vec<_> = (0..8).map(|i| dest(&format!("old-{i}"))).collect();
        let replacement: Vec<_> = (0..8).map(|i| dest(&format!("new-{i}"))).collect();
        let expected_original = serde_json::to_value(&original).unwrap();
        let expected_replacement = serde_json::to_value(&replacement).unwrap();
        let mut failures: Vec<_> = (0..8).map(|i| format!("destination-v2-b-{i}")).collect();
        failures.push(MANIFEST.into());
        for failed_key in failures {
            let store = Fake::default();
            save(&store, &original).unwrap();
            assert_eq!(
                read(&store).unwrap().1.len(),
                8,
                "positive eight-output setup"
            );
            *store.unwritable.borrow_mut() = failed_key.clone();
            assert!(save(&store, &replacement).is_err(), "{failed_key}");
            assert_eq!(
                serde_json::to_value(read(&store).unwrap().1).unwrap(),
                expected_original,
                "a failure at {failed_key} must preserve every original output and key"
            );
            store.unwritable.borrow_mut().clear();
            save(&store, &replacement).unwrap();
            assert_eq!(
                serde_json::to_value(read(&store).unwrap().1).unwrap(),
                expected_replacement
            );
            assert_eq!(store.read(MANIFEST).unwrap().as_deref(), Some("b:8"));
            save(&store, &original[..1]).unwrap();
            assert_eq!(store.read(MANIFEST).unwrap().as_deref(), Some("a:1"));
            assert_eq!(read(&store).unwrap().1[0].name, "old-0");
            for i in 0..8 {
                assert!(store
                    .read(&format!("destination-v2-b-{i}"))
                    .unwrap()
                    .is_none());
            }
        }
    }

    #[test]
    fn invalid_or_incomplete_committed_banks_never_trigger_a_replacement_save() {
        for manifest in ["bad:8", "a:9", "a:-1", "a:missing", "a", "a:1:2"] {
            let store = Fake::default();
            save(&store, &[dest("kept")]).unwrap();
            assert_eq!(read(&store).unwrap().1[0].name, "kept");
            store.write(MANIFEST, manifest).unwrap();
            let before = store.values.borrow().clone();
            assert!(read(&store).is_err(), "invalid manifest: {manifest}");
            assert!(save(&store, &[dest("replacement")]).is_err());
            assert_eq!(
                *store.values.borrow(),
                before,
                "no write or cleanup after invalid committed state"
            );
        }
        for index in 0..8 {
            for corruption in [None, Some("{invalid JSON")] {
                let store = Fake::default();
                let original: Vec<_> = (0..8).map(|i| dest(&format!("kept-{i}"))).collect();
                save(&store, &original).unwrap();
                assert_eq!(read(&store).unwrap().1.len(), 8);
                let key = format!("destination-v2-a-{index}");
                match corruption {
                    Some(value) => store.write(&key, value).unwrap(),
                    None => store.delete(&key).unwrap(),
                }
                let before = store.values.borrow().clone();
                assert!(read(&store).is_err(), "corrupt active slot {index}");
                assert!(
                    save(&store, &[]).is_err(),
                    "Remove must not erase a partially unreadable list"
                );
                assert_eq!(*store.values.borrow(), before);
            }
        }
    }
}
