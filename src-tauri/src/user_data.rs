//! Settings → General → Your settings: a settings backup in Downloads, its restore, and
//! deleting everything Mora stored on this PC. A backup never holds outputs, stream keys,
//! passwords or sign-ins.
use crate::audience::{self, settings::ChatSettings};
use crate::{alerts, destination_store, obs_scenes, panel_settings, window_prefs, AppState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

const VERSION: u32 = 1;
const MAX_BYTES: usize = 256 * 1024;
const NOT_A_BACKUP: &str = "This file is not a Mora settings backup.";
const NEWER: &str = "This backup is from a newer Mora. Update Mora, then try again.";

/// The chosen file. Every part is checked before any of it is applied.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    mora_settings: u32,
    panel: panel_settings::Settings,
    longest_delay: i64,
    obs_port: u16,
    start_with_windows: bool,
    alerts: alerts::Settings,
    chat: ChatSettings,
    channels: BTreeMap<String, String>,
    /// Theme and accent, which the panel keeps in its own storage.
    appearance: BTreeMap<String, String>,
}

/// The panel's appearance keys; nothing else in a file reaches its storage.
const APPEARANCE: [&str; 5] = [
    "mora.appearance",
    "mora.accent",
    "mora.accentCustom",
    "mora.themeCustom",
    "mora.darkTheme",
];

fn appearance_only(values: BTreeMap<String, String>) -> BTreeMap<String, String> {
    values
        .into_iter()
        .filter(|(key, value)| APPEARANCE.contains(&key.as_str()) && value.len() <= 32)
        .collect()
}

fn parse(text: &str) -> Result<Backup, String> {
    if text.len() > MAX_BYTES {
        return Err(NOT_A_BACKUP.into());
    }
    let value: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| NOT_A_BACKUP)?;
    match value["mora_settings"].as_u64() {
        Some(version) if version > u64::from(VERSION) => return Err(NEWER.into()),
        Some(version) if version == u64::from(VERSION) => {}
        _ => return Err(NOT_A_BACKUP.into()),
    }
    let mut backup: Backup = serde_json::from_value(value).map_err(|_| NOT_A_BACKUP)?;
    backup.chat = backup.chat.validate().map_err(|_| NOT_A_BACKUP)?;
    // The same rule as recording one: a bare letter would fire while typing.
    backup
        .panel
        .shortcuts
        .retain(|_, accel| crate::shortcut_is_safe(accel));
    backup.appearance = appearance_only(backup.appearance);
    obs_scenes::Settings {
        enabled: false,
        port: backup.obs_port,
        max_delay: backup.longest_delay,
    }
    .validate()
    .map_err(|_| NOT_A_BACKUP)?;
    Ok(backup)
}

/// The first free "Mora settings.json", so an earlier backup is never replaced.
fn write_new(folder: &Path, bytes: &[u8]) -> Result<String, String> {
    use std::io::Write;
    for number in 1..1000 {
        let name = match number {
            1 => "Mora settings.json".to_owned(),
            n => format!("Mora settings ({n}).json"),
        };
        match std::fs::File::create_new(folder.join(&name)) {
            Ok(mut file) => {
                return match file.write_all(bytes).and_then(|()| file.sync_all()) {
                    Ok(()) => Ok(name),
                    Err(_) => {
                        drop(file);
                        let _ = std::fs::remove_file(folder.join(&name));
                        Err("Could not save the backup in Downloads.".into())
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => break,
        }
    }
    Err("Could not save the backup in Downloads.".into())
}

/// Everything a backup holds, as it is now.
async fn current(
    appearance: BTreeMap<String, String>,
    state: &AppState,
    audience: &audience::Service,
) -> Backup {
    let panel = state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settings();
    let obs = state.scene.lock().await.view.settings.clone();
    let (chat, channels) = audience.backup().await;
    let alerts = state.alerts.lock().await.settings.clone();
    Backup {
        mora_settings: VERSION,
        panel,
        longest_delay: obs.max_delay,
        obs_port: obs.port,
        start_with_windows: window_prefs::starts_with_windows(),
        alerts,
        chat,
        channels,
        appearance: appearance_only(appearance),
    }
}

/// Saves the backup in Downloads and returns its file name.
#[tauri::command]
pub async fn back_up_settings(
    appearance: BTreeMap<String, String>,
    app: AppHandle,
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<String, String> {
    let backup = current(appearance, &state, &audience).await;
    let bytes = serde_json::to_vec_pretty(&backup).map_err(|_| "Could not encode settings.")?;
    let folder = app
        .path()
        .download_dir()
        .map_err(|_| "Could not find the Downloads folder.")?;
    tokio::task::spawn_blocking(move || write_new(&folder, &bytes))
        .await
        .map_err(|_| "Could not save the backup in Downloads.")?
}

/// Saves every part of a backup, stopping at the first that fails.
async fn apply(
    backup: Backup,
    state: &AppState,
    audience: &audience::Service,
) -> Result<(), String> {
    audience
        .restore_backup(backup.chat, &backup.channels)
        .await?;
    state.alerts.lock().await.set(backup.alerts)?;
    {
        let mut scene = state.scene.lock().await;
        let settings = obs_scenes::Settings {
            enabled: scene.view.settings.enabled,
            port: backup.obs_port,
            max_delay: backup.longest_delay,
        };
        scene.save(settings)?;
    }
    if backup.start_with_windows != window_prefs::starts_with_windows() {
        window_prefs::start_with_windows(backup.start_with_windows)?;
    }
    state
        .panel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update(|current| {
            // These describe this PC, not a choice the streamer made.
            let (seen, hint, position) = (
                current.setup_seen,
                current.tray_hint_shown,
                current.window_position,
            );
            *current = backup.panel;
            current.setup_seen = seen;
            current.tray_hint_shown = hint;
            current.window_position = position;
        })
}

/// Applies a backup and returns its theme for the panel to store. The panel restarts Mora
/// next, which is what puts the restored settings to work. If one part cannot be saved, the
/// parts before it are put back, so a failed restore changes nothing.
#[tauri::command]
pub async fn restore_settings(
    text: String,
    state: State<'_, AppState>,
    audience: State<'_, audience::Service>,
) -> Result<BTreeMap<String, String>, String> {
    let backup = parse(&text)?;
    let broadcasting = match state.relay.lock().await.as_ref() {
        Some(relay) => relay.snapshot().await.broadcasting,
        None => false,
    };
    if let Some(reason) = crate::restart_blocker(&state, broadcasting).await {
        return Err(reason.into());
    }
    let _edit = state.panel_mutation.lock().await;
    let before = current(BTreeMap::new(), &state, &audience).await;
    let appearance = backup.appearance.clone();
    if let Err(error) = apply(backup, &state, &audience).await {
        if let Err(undo) = apply(before, &state, &audience).await {
            tracing::error!(%undo, "a failed restore could not be undone");
        }
        return Err(error);
    }
    Ok(appearance)
}

/// Set once a deletion starts, so the exit writes none of Mora's files again and removes what a
/// busy file kept.
static DELETED: AtomicBool = AtomicBool::new(false);

pub fn deleted() -> bool {
    DELETED.load(Ordering::SeqCst)
}

/// Every Windows Credential Manager account any version of Mora has used.
fn accounts() -> Vec<String> {
    let mut accounts = destination_store::accounts();
    accounts.extend(
        [
            crate::CRED_ACCT_EGRESS,
            crate::CRED_ACCT_PUBLISH,
            crate::CRED_ACCT_VERTICAL,
            crate::CRED_ACCT_OVERLAY,
            crate::CRED_ACCT_LEGACY_LICENCES[0],
            crate::CRED_ACCT_LEGACY_LICENCES[1],
            obs_scenes::ACCOUNT,
            crate::tiktok_live::ACCOUNT,
        ]
        .map(str::to_owned),
    );
    accounts.extend(audience::ACCOUNTS.map(str::to_owned));
    accounts
}

fn delete_accounts() -> bool {
    let mut complete = true;
    for account in accounts() {
        let deleted = crate::cred(&account).map(|entry| entry.delete_credential());
        complete &= matches!(deleted, Ok(Ok(()) | Err(keyring::Error::NoEntry)));
    }
    complete
}

/// Mora's own data folder, and nothing if Windows reports any other path.
fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    (dir.file_name()?.to_str()? == app.config().identifier).then_some(dir)
}

fn delete_folder(folder: Option<PathBuf>) -> bool {
    let Some(folder) = folder else {
        return false;
    };
    match std::fs::remove_dir_all(folder) {
        Ok(()) => true,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Deletes every key, sign-in and setting, then quits. OBS's own files stay as they are.
#[tauri::command]
pub async fn delete_all_data(
    confirmed: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if !confirmed {
        return Err("Confirm deleting Mora's data first.".into());
    }
    // A second try after an incomplete deletion: Mora already stopped, only the files remain.
    if !deleted() {
        let relay = crate::take_idle(&state, false).await?;
        crate::finish_idle_restart(&state, &app.state::<audience::Service>(), relay).await;
        DELETED.store(true, Ordering::SeqCst);
    }
    let folder = data_dir(&app);
    let complete = tokio::task::spawn_blocking(move || {
        let accounts = delete_accounts();
        let autostart = window_prefs::start_with_windows(false).is_ok();
        delete_folder(folder) && accounts && autostart
    })
    .await
    .unwrap_or(false);
    if !complete {
        return Err(
            "Some Mora data could not be deleted. Try again, or close Mora to finish.".into(),
        );
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.clear_all_browsing_data();
    }
    // The panel clears its own storage when this returns; WebView2 needs a moment to write it.
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        app.exit(0);
    });
    Ok(())
}

/// The last step of the exit, once logging has closed: the logs, and anything a busy file or a
/// background task left after the deletion. WebView2 holds its own folder until Mora has gone, so
/// that emptied browser profile stays.
pub fn finish_deletion(app: &AppHandle) {
    if deleted() {
        delete_accounts();
        delete_folder(data_dir(app));
        delete_folder(crate::app_logging::log_dir());
    }
}

// unit: backup files and folder names; the real stores are Windows Credential Manager and app data.
#[cfg(test)]
mod tests {
    use super::*;

    fn backup() -> Backup {
        Backup {
            mora_settings: VERSION,
            panel: panel_settings::Settings {
                shortcuts: BTreeMap::from([
                    ("add".into(), "Ctrl+Alt+KeyD".into()),
                    ("remove".into(), "KeyA".into()),
                ]),
                ..Default::default()
            },
            longest_delay: 180,
            obs_port: 4455,
            start_with_windows: false,
            alerts: Default::default(),
            chat: Default::default(),
            channels: BTreeMap::from([("twitch".into(), "examplestreamer".into())]),
            appearance: BTreeMap::from([
                ("mora.accent".into(), "sky".into()),
                ("mora.chatTab".into(), "chatTabDock".into()),
            ]),
        }
    }

    #[test]
    fn a_backup_reads_back_without_unsafe_shortcuts_or_unknown_storage_keys() {
        let text = serde_json::to_string(&backup()).unwrap();
        let read = parse(&format!("\u{feff}{text}")).unwrap();
        assert_eq!(
            read.panel.shortcuts,
            BTreeMap::from([("add".into(), "Ctrl+Alt+KeyD".into())])
        );
        assert_eq!(
            read.appearance,
            BTreeMap::from([("mora.accent".into(), "sky".into())])
        );
        assert_eq!(read.longest_delay, 180);
        assert_eq!(read.channels["twitch"], "examplestreamer");
    }

    #[test]
    fn other_files_and_newer_backups_are_refused() {
        let good = serde_json::to_value(backup()).unwrap();
        let mut newer = good.clone();
        newer["mora_settings"] = 2.into();
        assert_eq!(parse(&newer.to_string()).err().unwrap(), NEWER);
        let mut delay = good.clone();
        delay["longest_delay"] = 9999.into();
        let mut extra = good;
        extra["stream_key"] = "invented".into();
        for text in [
            "",
            "[]",
            "{}",
            "not json",
            &delay.to_string(),
            &extra.to_string(),
            &" ".repeat(MAX_BYTES + 1),
        ] {
            assert_eq!(parse(text).err().unwrap(), NOT_A_BACKUP);
        }
    }

    #[test]
    fn an_earlier_backup_is_never_replaced() {
        let folder = std::env::temp_dir().join(format!(
            "mora-backup-{}",
            streamshift_relay::gen_publish_token()
        ));
        std::fs::create_dir(&folder).unwrap();
        let names = [write_new(&folder, b"one"), write_new(&folder, b"two")];
        let first = std::fs::read(folder.join("Mora settings.json")).unwrap();
        let missing = write_new(&folder.join("gone"), b"three");
        std::fs::remove_dir_all(folder).unwrap();
        assert_eq!(names[0].as_deref(), Ok("Mora settings.json"));
        assert_eq!(names[1].as_deref(), Ok("Mora settings (2).json"));
        assert_eq!(first, b"one");
        assert!(missing.is_err());
    }

    /// Credential accounts are versioned names, so a new one that Delete all data misses fails.
    #[test]
    fn deleting_all_data_covers_every_credential_account_in_the_source() {
        fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, found);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    found.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let known = accounts();
        let mut seen = 0;
        for file in files {
            for literal in std::fs::read_to_string(&file).unwrap().split('"') {
                let versioned = literal.rsplit_once("-v").is_some_and(|(name, version)| {
                    !name.is_empty()
                        && !version.is_empty()
                        && version.bytes().all(|b| b.is_ascii_digit())
                        && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                });
                if versioned {
                    seen += 1;
                    assert!(
                        known.iter().any(|account| account == literal),
                        "{literal} in {} is not deleted",
                        file.display()
                    );
                }
            }
        }
        assert!(seen >= 10, "the scan must find the accounts");
        assert!(known.contains(&"destination-v2-b-7".to_owned()));
    }
}
