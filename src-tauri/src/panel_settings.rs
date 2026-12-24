//! Settings the streamer changes on the panel that the backend acts on: the delays, global
//! shortcuts, the delay badge and first-run progress.
//!
//! They used to live in the webview's localStorage and were pushed to the backend each launch, so
//! clearing WebView2 data reset them while backend files survived, and the shortcuts were the
//! defaults until the panel's script ran. The backend now owns them in `panel-settings.json`,
//! applies them at startup and saves each change from the command that makes it. The panel
//! imports its old localStorage values once, when no file exists yet.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use streamshift_core::config::HARD_CAP_MAX_DELAY_SECS;

/// Settings → Shortcuts, in panel order: apply 30 s, 60 s or 2 min, back to live, and jump
/// viewers 10 s or 30 s closer to live.
pub const SHORTCUT_ACTIONS: [&str; 6] = ["add", "p60", "p120", "remove", "ahead10", "ahead30"];
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Legacy {
    pub max_delay: Option<i64>,
    pub shortcuts: BTreeMap<String, String>,
    pub badge: bool,
    pub start_delay: i64,
    pub setup_seen: bool,
    pub encoder: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The delay the next stream starts with; 0 starts live.
    pub start_delay: i64,
    /// The delay last selected on Live.
    pub add_delay: i64,
    /// Action to accelerator, as the panel records it ("Ctrl+Alt+KeyD"); empty means unset.
    pub shortcuts: BTreeMap<String, String>,
    /// The delay badge's local server is on.
    pub badge: bool,
    /// OBS has streamed through Mora once, so the panel opens on Live.
    pub setup_seen: bool,
    /// "obs" or "slobs".
    pub encoder: String,
    /// None also represents profiles written before language selection was available.
    pub language: Option<String>,
    /// × hides Mora to the notification area instead of quitting.
    pub close_to_tray: bool,
    /// A start with Windows opens minimised (to the tray when `close_to_tray` is on).
    pub start_minimised: bool,
    /// The one-time "still running in the tray" notification has been shown.
    pub tray_hint_shown: bool,
    /// The window's last outer position in physical pixels, reused when it still fits a monitor.
    pub window_position: Option<(i32, i32)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            start_delay: 0,
            add_delay: 30,
            shortcuts: BTreeMap::from([
                ("add".into(), "Ctrl+Alt+KeyD".into()),
                ("remove".into(), "Ctrl+Alt+KeyR".into()),
            ]),
            badge: false,
            setup_seen: false,
            encoder: "obs".into(),
            language: None,
            close_to_tray: false,
            start_minimised: false,
            tray_hint_shown: false,
            window_position: None,
        }
    }
}

impl Settings {
    /// Keep only values the panel could have set, so a hand-edited or old file cannot carry
    /// an out-of-range delay or an unknown shortcut action into the backend.
    fn normalized(mut self) -> Self {
        let cap = i64::from(HARD_CAP_MAX_DELAY_SECS);
        self.start_delay = (self.start_delay.clamp(0, cap) / 2) * 2;
        if self.add_delay <= 0 {
            self.add_delay = 30;
        }
        self.add_delay = self.add_delay.min(cap);
        // 3.0.2 and earlier had "Jump to 30 s", which Apply 30 s delay now does. Its key moves
        // there unless that action already has one. "Jump to 10 s" has no successor.
        if let Some(accel) = self.shortcuts.remove("p30") {
            if self.shortcuts.get("add").is_none_or(String::is_empty) {
                self.shortcuts.insert("add".into(), accel);
            }
        }
        self.shortcuts.retain(|action, accel| {
            SHORTCUT_ACTIONS.contains(&action.as_str()) && accel.len() <= 64
        });
        if self.encoder != "slobs" {
            self.encoder = "obs".into();
        }
        if let Some(code) = &self.language {
            self.language = Some(
                crate::language::Language::from_code(Some(code))
                    .code()
                    .into(),
            );
        }
        self
    }
}

#[derive(Clone, Serialize)]
pub struct View {
    /// Whether the settings came from a file; when false the panel imports its old values once.
    pub saved: bool,
    pub load_error: Option<&'static str>,
    pub settings: Settings,
}

#[derive(Default)]
pub struct Store {
    pub launch_language: crate::language::Language,
    path: Option<PathBuf>,
    view: Option<View>,
}

impl Store {
    pub fn load(&mut self, path: PathBuf) {
        let loaded = read(&path);
        self.launch_language = crate::language::Language::from_code(
            loaded
                .as_ref()
                .ok()
                .and_then(|settings| settings.as_ref())
                .and_then(|settings| settings.language.as_deref()),
        );
        if let Err(error) = &loaded {
            tracing::warn!(%error, "panel settings could not be read; using defaults");
        }
        let saved = matches!(loaded, Ok(Some(_)));
        self.view = Some(View {
            saved,
            load_error: loaded.is_err().then_some(
                "Mora could not read panel-settings.json. Move it out of the Mora settings folder and restart Mora to use fresh settings.",
            ),
            settings: loaded.ok().flatten().unwrap_or_default().normalized(),
        });
        self.path = Some(path);
    }
    pub fn view(&self) -> View {
        self.view.clone().unwrap_or(View {
            saved: false,
            load_error: None,
            settings: Settings::default(),
        })
    }
    pub fn settings(&self) -> Settings {
        self.view().settings
    }
    pub fn check_writable(&self) -> Result<(), String> {
        match self.view.as_ref().and_then(|view| view.load_error) {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }
    /// Change and save the settings. Unchanged values skip the write, except the first change,
    /// which creates the file so the panel's one-time import does not repeat.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        self.check_writable()?;
        let current = self.view();
        let mut next = current.settings.clone();
        change(&mut next);
        let next = next.normalized();
        if current.saved && next == current.settings {
            return Ok(());
        }
        if let Some(path) = &self.path {
            write(path, &next)?;
        }
        self.view = Some(View {
            saved: true,
            load_error: None,
            settings: next,
        });
        Ok(())
    }
}

fn read(path: &PathBuf) -> Result<Option<Settings>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("unreadable".into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "unreadable")?;
    if bytes.len() as u64 >= MAX_BYTES {
        return Err("too large".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "not valid".into())
}

fn write(path: &PathBuf, settings: &Settings) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().ok_or("Invalid app data location.")?)
        .map_err(|_| "Could not create the settings folder.")?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec(settings).map_err(|_| "Could not encode settings.")?,
    )
    .map_err(|_| "Could not save settings.")?;
    std::fs::rename(tmp, path).map_err(|_| "Could not replace the settings file.".into())
}

// unit: damaged settings files injected; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        std::env::temp_dir().join(format!(
            "mora-panel-{}",
            streamshift_relay::gen_publish_token()
        ))
    }

    #[test]
    fn unreadable_panel_settings_survive_an_import_or_later_edit() {
        let dir = folder();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panel-settings.json");
        let original = b"{part of the original profile";
        std::fs::write(&path, original).unwrap();
        let mut store = Store::default();
        store.load(path.clone());
        let attempted = store.update(|s| s.start_delay = 60);
        let retained = std::fs::read(&path).unwrap();
        std::fs::write(&path, br#"{"start_delay":42}"#).unwrap();
        store.load(path.clone());
        let repaired_delay = store.settings().start_delay;
        let repaired_write = store.update(|s| s.start_delay = 64);
        let mut restarted = Store::default();
        restarted.load(path);
        let after_restart = restarted.settings().start_delay;
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            retained, original,
            "a startup import must preserve the original bytes"
        );
        assert!(attempted.is_err(), "a blocked change must reach the caller");
        assert_eq!(repaired_delay, 42);
        assert!(repaired_write.is_ok());
        assert_eq!(after_restart, 64);
    }

    #[test]
    fn changes_survive_a_restart_and_the_first_change_marks_the_import_done() {
        let dir = folder();
        let path = dir.join("panel-settings.json");
        let mut first = Store::default();
        first.load(path.clone());
        assert!(!first.view().saved, "no file yet: the panel imports once");
        first
            .update(|s| {
                s.start_delay = 60;
                s.add_delay = 90;
                s.shortcuts.insert("ahead10".into(), "F8".into());
                s.badge = true;
            })
            .unwrap();
        let mut second = Store::default();
        second.load(path.clone());
        let view = second.view();
        let _ = std::fs::remove_dir_all(dir);
        assert!(view.saved);
        assert_eq!(view.settings.start_delay, 60);
        assert_eq!(view.settings.add_delay, 90);
        assert_eq!(view.settings.shortcuts["ahead10"], "F8");
        assert_eq!(
            view.settings.shortcuts["add"], "Ctrl+Alt+KeyD",
            "defaults kept"
        );
    }

    #[test]
    fn an_unchanged_import_still_creates_the_file() {
        let dir = folder();
        let path = dir.join("panel-settings.json");
        let mut store = Store::default();
        store.load(path.clone());
        store.update(|_| {}).unwrap();
        let exists = path.exists();
        let _ = std::fs::remove_dir_all(dir);
        assert!(exists, "otherwise a fresh install imports on every launch");
    }

    #[test]
    fn shortcuts_saved_by_3_0_2_keep_their_keys_where_an_action_survives() {
        let dir = folder();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panel-settings.json");
        std::fs::write(
            &path,
            r#"{"shortcuts":{"add":"","remove":"Ctrl+Alt+KeyR","p10":"F7","p30":"F8","p60":"F9","p120":"F10"}}"#,
        )
        .unwrap();
        let mut moved = Store::default();
        moved.load(path.clone());
        std::fs::write(&path, r#"{"shortcuts":{"add":"Ctrl+Alt+KeyD","p30":"F8"}}"#).unwrap();
        let mut kept = Store::default();
        kept.load(path);
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(
            moved.settings().shortcuts,
            BTreeMap::from([
                ("add".into(), "F8".into()),
                ("remove".into(), "Ctrl+Alt+KeyR".into()),
                ("p60".into(), "F9".into()),
                ("p120".into(), "F10".into()),
            ]),
            "Jump to 30 s becomes Apply 30 s delay; Jump to 10 s has no successor"
        );
        assert_eq!(
            kept.settings().shortcuts,
            BTreeMap::from([("add".into(), "Ctrl+Alt+KeyD".into())]),
            "an existing Apply 30 s delay key wins"
        );
    }

    #[test]
    fn a_damaged_or_hand_edited_file_cannot_push_bad_values_into_the_backend() {
        let dir = folder();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panel-settings.json");
        std::fs::write(
            &path,
            r#"{"start_delay":9999,"add_delay":-5,"shortcuts":{"explode":"F1","add":"F2"},"games":["minecraft","valorant"],"encoder":"vlc"}"#,
        )
        .unwrap();
        let mut store = Store::default();
        store.load(path.clone());
        let settings = store.settings();
        std::fs::write(&path, b"{not json").unwrap();
        let mut broken = Store::default();
        broken.load(path);
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(settings.start_delay, i64::from(HARD_CAP_MAX_DELAY_SECS));
        assert_eq!(settings.add_delay, 30);
        assert_eq!(settings.shortcuts.len(), 1);
        assert_eq!(settings.shortcuts["add"], "F2");
        assert_eq!(settings.encoder, "obs");
        assert!(
            !broken.view().saved,
            "a damaged file has no usable saved settings"
        );
        assert_eq!(broken.settings(), Settings::default());
    }
}
