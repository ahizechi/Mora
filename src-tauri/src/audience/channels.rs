//! Chat channels remembered across restarts. Only the channel shown in
//! the Chat list is saved: service keys never reach this file.
use super::SOURCES;
use serde_json::{Map, Value};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const READ_ERROR: &str = "Could not read saved chat channels. The existing file was kept.";
const WRITE_ERROR: &str = "Chat changed for this session, but could not be saved. Mora will retry.";

#[derive(Default)]
pub(super) struct Channels {
    path: Option<PathBuf>,
    saved: [Option<String>; 4],
    dirty: bool,
    load_failed: bool,
    last_attempt: Option<Instant>,
}

impl Channels {
    /// Missing is first run. Invalid and inaccessible files remain protected.
    pub fn load(path: PathBuf) -> Self {
        let mut state = Self {
            path: Some(path),
            ..Self::default()
        };
        match std::fs::read(state.path.as_ref().unwrap()) {
            Ok(bytes) => {
                if let Ok(map) = serde_json::from_slice::<Map<String, Value>>(&bytes) {
                    for (slot, source) in SOURCES.iter().enumerate() {
                        match map.get(*source) {
                            None => {}
                            Some(Value::String(value)) if valid(value) => {
                                state.saved[slot] = Some(value.clone())
                            }
                            Some(_) => state.load_failed = true,
                        }
                    }
                } else {
                    state.load_failed = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => state.load_failed = true,
        }
        state
    }

    pub fn error(&self) -> Option<&'static str> {
        if self.load_failed {
            Some(READ_ERROR)
        } else if self.dirty {
            Some(WRITE_ERROR)
        } else {
            None
        }
    }

    pub fn retry(&mut self) {
        if self.dirty
            && !self.load_failed
            && self
                .last_attempt
                .is_some_and(|attempt| attempt.elapsed() >= Duration::from_secs(5))
        {
            let _ = self.persist();
        }
    }

    pub fn saved(&self) -> [Option<String>; 4] {
        self.saved.clone()
    }
    pub fn set(&mut self, slot: usize, value: Option<String>) -> Result<(), &'static str> {
        let value = value.filter(|value| valid(value));
        if self.saved[slot] == value && !self.dirty {
            return self.error().map_or(Ok(()), Err);
        }
        self.saved[slot] = value;
        self.persist()
    }

    fn persist(&mut self) -> Result<(), &'static str> {
        if self.load_failed {
            return Err(READ_ERROR);
        }
        self.last_attempt = Some(Instant::now());
        self.dirty = self
            .path
            .as_ref()
            .is_some_and(|path| write(path, &self.saved).is_err());
        self.error().map_or(Ok(()), Err)
    }
}

fn valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn write(path: &Path, saved: &[Option<String>; 4]) -> Result<(), String> {
    let map: Map<String, Value> = SOURCES
        .iter()
        .zip(saved)
        .filter_map(|(source, value)| Some(((*source).to_owned(), Value::from(value.clone()?))))
        .collect();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, Value::Object(map).to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, path).map_err(|e| e.to_string())
}

// unit: storage write failures injected; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_channels_are_protected_from_edits() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("channels.json");
        let damaged = b"{ incomplete";
        std::fs::write(&path, damaged).unwrap();
        let mut channels = Channels::load(path.clone());
        assert_eq!(channels.set(0, Some("fixture".into())), Err(READ_ERROR));
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }

    #[test]
    fn identical_channel_changes_retry_after_a_failed_write() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("channels.json");
        let temporary = path.with_extension("json.tmp");
        for desired in [Some("new_channel".to_owned()), None] {
            std::fs::write(&path, br#"{"twitch":"old_channel","kick":"keep_channel"}"#).unwrap();
            let original = std::fs::read(&path).unwrap();
            let mut channels = Channels::load(path.clone());
            std::fs::create_dir(&temporary).unwrap();
            assert_eq!(channels.set(0, desired.clone()), Err(WRITE_ERROR));
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(channels.saved()[0], desired);
            std::fs::remove_dir(&temporary).unwrap();
            channels.set(0, desired.clone()).unwrap();
            let reloaded = Channels::load(path.clone()).saved();
            assert_eq!(
                reloaded[0], desired,
                "retry must persist additions and removals"
            );
            assert_eq!(reloaded[3].as_deref(), Some("keep_channel"));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
