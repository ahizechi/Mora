//! Narrow OBS Custom Browser Dock edit. OBS owns this INI file; touch one JSON value
//! only while OBS is closed, keep a backup, and replace the file from a sibling temp.
use crate::files::atomic_replace;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::flavour::DOCK_UUID;

/// One of Mora's OBS docks: its title in OBS and its stable id in OBS's own spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    title: &'static str,
    uuid: &'static str,
}
pub(super) const CHAT: Entry = Entry {
    title: crate::flavour::DOCK_TITLE,
    uuid: DOCK_UUID,
};
pub(super) const VIEWERS: Entry = Entry {
    title: crate::flavour::VIEWERS_DOCK_TITLE,
    uuid: crate::flavour::VIEWERS_DOCK_UUID,
};

fn obs_uuid(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '{' | '}' | '-'))
        .collect::<String>()
        .to_ascii_lowercase()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AddResult {
    Added,
    AlreadyAdded,
    ObsOpen,
}

/// Whether OBS's settings already hold Mora's dock with the current link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Presence {
    Current,
    /// Mora's dock is there with an older link (Make a new link) or a duplicate.
    Outdated,
    Missing,
}

// libobs escapes every INI value on save (`\` as `\\`, CR as `\r`, LF as `\n`) and reverses
// that on load (`libobs/util/config-file.c`), so a dock title holding a quote is saved as `\\"`.
fn ini_unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        let replaced = match (c, chars.peek()) {
            ('\\', Some('\\')) => Some('\\'),
            ('\\', Some('r')) => Some('\r'),
            ('\\', Some('n')) => Some('\n'),
            _ => None,
        };
        match replaced {
            Some(r) => {
                chars.next();
                out.push(r);
            }
            None => out.push(c),
        }
    }
    out
}

fn ini_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

/// The folder whose `user.ini` OBS opens. OBS 31+ reads `[Locations] Configuration` from
/// `%APPDATA%\obs-studio\global.ini` and uses it when that path exists
/// (`frontend/OBSApp.cpp`, `InitGlobalConfig`); otherwise the default folder.
pub(super) fn config_root(appdata: &Path) -> PathBuf {
    let default = appdata.join("obs-studio");
    let Ok(text) = fs::read_to_string(default.join("global.ini")) else {
        return default;
    };
    match ini_value(&text, "Locations", "Configuration") {
        Some(value) => located(&value).unwrap_or(default),
        None => default,
    }
}

/// `obs-studio` inside a folder named in `[Locations]`, when OBS would use that folder.
pub(super) fn located(value: &str) -> Option<PathBuf> {
    let location = PathBuf::from(value);
    (!location.as_os_str().is_empty() && location.is_dir()).then(|| location.join("obs-studio"))
}

/// The first value of `key` in `[section]`, unescaped as libobs reads it.
pub(super) fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if let Some(name) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            inside = name.eq_ignore_ascii_case(section);
        } else if inside {
            if let Some((found, value)) = trimmed.split_once('=') {
                if found.trim().eq_ignore_ascii_case(key) {
                    return Some(ini_unescape(value.trim()));
                }
            }
        }
    }
    None
}

/// A portable OBS keeps its settings in `<OBS folder>\config`, where the OBS folder holds
/// `bin\64bit\obs64.exe` (`frontend/obs-main.cpp` BASE_PATH "../.." and CONFIG_PATH). OBS is
/// portable with `--portable` or a marker file there; Mora cannot read OBS's command line, so
/// a `config\obs-studio` folder OBS already made beside it counts too. Returns the folder that
/// holds `obs-studio`, in place of `%APPDATA%`.
pub(super) fn portable_config(obs_exe: &Path) -> Option<PathBuf> {
    let root = obs_exe.parent()?.parent()?.parent()?;
    let config = root.join("config");
    let marked = [
        "portable_mode",
        "obs_portable_mode",
        "portable_mode.txt",
        "obs_portable_mode.txt",
    ]
    .iter()
    .any(|marker| root.join(marker).is_file());
    (marked || config.join("obs-studio").is_dir()).then_some(config)
}

/// The folder whose `user.ini` the streamer's OBS opens. A portable OBS ignores
/// `[Locations]` and always uses its own folder (`OBSApp::InitGlobalConfig`).
pub(super) fn settings_root(appdata: &Path, obs_exe: Option<&Path>) -> PathBuf {
    match obs_exe.and_then(portable_config) {
        Some(config) => config.join("obs-studio"),
        None => config_root(appdata),
    }
}

/// Only an absolute path to an existing `obs64.exe` is worth keeping or using.
fn usable_obs(path: &Path) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("obs64.exe"))
        && path.is_file()
}

/// The OBS Mora last saw running, so Add can find a portable OBS after it closes.
pub(super) fn recall(memory: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(memory).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let path = PathBuf::from(value["obs64"].as_str()?);
    usable_obs(&path).then_some(path)
}

/// Keep the running OBS's path; unchanged or unusable paths write nothing.
pub(super) fn remember(memory: &Path, obs_exe: &Path) {
    if !usable_obs(obs_exe) || recall(memory).as_deref() == Some(obs_exe) {
        return;
    }
    let Some(text) = obs_exe.to_str() else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec(&json!({ "obs64": text })) {
        let _ = atomic_replace(memory, &bytes);
    }
}

pub(super) fn ini_path(root: &Path) -> PathBuf {
    let user = root.join("user.ini");
    if user.is_file() {
        user
    } else {
        root.join("global.ini")
    }
}

/// Every line holding `key` in `[section]`, and the line where that section ends when another
/// follows it.
fn ini_place(lines: &[&str], section: &str, key: &str) -> (Vec<usize>, Option<usize>) {
    let mut inside = false;
    let mut section_end = None;
    let mut key_at = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if let Some(name) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            if inside && section_end.is_none() {
                section_end = Some(index);
            }
            inside = name.eq_ignore_ascii_case(section);
            if inside {
                section_end = None;
            }
        } else if inside
            && line
                .split_once('=')
                .is_some_and(|(found, _)| found.trim().eq_ignore_ascii_case(key))
        {
            key_at.push(index);
        }
    }
    (key_at, section_end)
}

/// `input` with `key` set in `[section]` wherever it is repeated, every other line and the line
/// endings kept.
pub(super) fn ini_with(input: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if input.contains("\r\n") { "\r\n" } else { "\n" };
    let entry = format!("{key}={}", ini_escape(value));
    let mut lines: Vec<&str> = input.split('\n').collect();
    let (key_at, section_end) = ini_place(&lines, section, key);
    let heading = format!("[{section}]");
    if !key_at.is_empty() {
        let with_cr = format!("{entry}\r");
        for index in key_at {
            lines[index] = if lines[index].ends_with('\r') {
                &with_cr
            } else {
                &entry
            };
        }
        return lines.join("\n");
    }
    if let Some(index) = section_end {
        let line = format!("{entry}{}", newline.trim_end_matches('\n'));
        lines.insert(index, &line);
        return lines.join("\n");
    }
    let separator = if input.is_empty() || input.ends_with('\n') {
        ""
    } else {
        newline
    };
    let has_section = lines.iter().any(|line| {
        line.trim()
            .trim_start_matches('\u{feff}')
            .eq_ignore_ascii_case(&heading)
    });
    if has_section {
        format!("{input}{separator}{entry}{newline}")
    } else {
        format!("{input}{separator}{heading}{newline}{entry}{newline}")
    }
}

/// The edited INI text (None when the dock is already current) and whether any entry of
/// Mora's was found.
fn update_text(input: &str, url: &str, entry: Entry) -> Result<(Option<String>, bool), String> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut docks: Vec<Value> = match ini_place(&lines, "BasicWindow", "ExtraBrowserDocks")
        .0
        .last()
    {
        Some(&index) => {
            let (_, raw) = lines[index]
                .split_once('=')
                .ok_or("OBS dock list is unreadable.")?;
            serde_json::from_str(&ini_unescape(raw.trim()))
                .map_err(|_| "OBS dock list is unreadable.")?
        }
        None => Vec::new(),
    };
    // Ours is the entry's stable UUID in any spelling, or any entry pointing at its waiting
    // page (a hand-added dock or an older token). Keep one; OBS keys dock layout by title, so
    // a second "Mora chat" would collide.
    let page = url.split('?').next().unwrap_or(url);
    let ours = |item: &Value| {
        item["uuid"].as_str().map(obs_uuid).as_deref() == Some(entry.uuid)
            || item["url"].as_str().is_some_and(|other| {
                other
                    .split('?')
                    .next()
                    .is_some_and(|other| other.eq_ignore_ascii_case(page))
            })
    };
    let wanted = json!({"title":entry.title,"url":url,"uuid":entry.uuid});
    let before = docks.len();
    let first = docks.iter().position(&ours);
    let found = first.is_some();
    let changed = match first {
        Some(index) => {
            let current = docks[index] != wanted;
            docks[index] = wanted;
            let mut position = 0;
            docks.retain(|item| {
                position += 1;
                position - 1 == index || !ours(item)
            });
            current || docks.len() != before
        }
        None => {
            docks.push(wanted);
            true
        }
    };
    if !changed {
        return Ok((None, found));
    }
    let value = serde_json::to_string(&docks).map_err(|_| "OBS dock list is unreadable.")?;
    let text = ini_with(input, "BasicWindow", "ExtraBrowserDocks", &value);
    Ok((Some(text), found))
}

/// Copies one of OBS's own files beside itself before Mora changes it. An earlier backup is
/// never replaced, so the settings from before Mora stay; an identical one is not repeated.
pub(super) fn back_up(path: &Path) -> Result<(), String> {
    const FAILED: &str = "Could not back up OBS settings.";
    let bytes = fs::read(path).map_err(|_| FAILED)?;
    let kind = path
        .extension()
        .and_then(|kind| kind.to_str())
        .unwrap_or("txt");
    for number in 1..1000 {
        let copy = path.with_extension(match number {
            1 => format!("mora-backup.{kind}"),
            n => format!("mora-backup-{n}.{kind}"),
        });
        match OpenOptions::new().write(true).create_new(true).open(&copy) {
            Ok(mut file) => {
                return file
                    .write_all(&bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|_| {
                        drop(file);
                        let _ = fs::remove_file(&copy);
                        FAILED.into()
                    });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(&copy).is_ok_and(|kept| kept == bytes) {
                    return Ok(());
                }
            }
            Err(_) => break,
        }
    }
    Err(FAILED.into())
}

pub(super) fn add_with(
    root: &Path,
    url: &str,
    entry: Entry,
    obs_running: impl FnOnce() -> Result<bool, String>,
    replace: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> Result<AddResult, String> {
    if !root.is_dir() {
        return Err("OBS settings were not found.".into());
    }
    // Reading is safe while OBS runs; only a write must wait, because OBS rewrites the
    // file on exit. A dock that is already current needs no OBS restart.
    let path = ini_path(root);
    let original = if path.exists() {
        fs::read(&path).map_err(|_| "Could not read OBS settings.")?
    } else {
        Vec::new()
    };
    let text = std::str::from_utf8(&original).map_err(|_| "OBS settings are not UTF-8.")?;
    let (updated, _) = update_text(text, url, entry)?;
    let Some(updated) = updated else {
        return Ok(AddResult::AlreadyAdded);
    };
    if obs_running()? {
        return Ok(AddResult::ObsOpen);
    }
    if path.exists() {
        back_up(&path)?;
    }
    replace(&path, updated.as_bytes()).map_err(|_| "Could not update OBS settings.")?;
    Ok(AddResult::Added)
}

/// Read-only, so safe while OBS runs: OBS rewrites the file only when it exits.
pub(super) fn presence(root: &Path, url: &str, entry: Entry) -> Result<Presence, String> {
    let path = ini_path(root);
    if !path.exists() {
        return Ok(Presence::Missing);
    }
    let original = fs::read(&path).map_err(|_| "Could not read OBS settings.")?;
    let text = std::str::from_utf8(&original).map_err(|_| "OBS settings are not UTF-8.")?;
    Ok(match update_text(text, url, entry)? {
        (None, _) => Presence::Current,
        (Some(_), true) => Presence::Outdated,
        (Some(_), false) => Presence::Missing,
    })
}

pub(super) fn add(
    root: &Path,
    url: &str,
    entry: Entry,
    obs_running: impl FnOnce() -> Result<bool, String>,
) -> Result<AddResult, String> {
    add_with(root, url, entry, obs_running, atomic_replace)
}

pub(super) fn add_to_observed_install(
    appdata: &Path,
    url: &str,
    entry: Entry,
    mut observe: impl FnMut() -> (Result<bool, String>, Option<PathBuf>),
) -> Result<AddResult, String> {
    let (running, exe) = observe();
    let root = settings_root(appdata, exe.as_deref());
    // Resolving a portable install and preparing the INI can take time.
    // Recheck a closed OBS immediately before add backs up and writes the file.
    add(&root, url, entry, || match running {
        Ok(false) => observe().0,
        other => other,
    })
}

// unit: OBS ini files in disposable folders; the real path is OBS's own profile.
#[cfg(test)]
mod tests {
    use super::*;
    fn root() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "mora-obs-dock-{}",
            streamshift_relay::gen_publish_token()
        ));
        fs::create_dir(&path).unwrap();
        path
    }
    #[test]
    fn obs_opening_during_dock_setup_preserves_the_ini_and_existing_backup() {
        let appdata = root();
        let settings = appdata.join("obs-studio");
        fs::create_dir(&settings).unwrap();
        let ini = settings.join("user.ini");
        let backup = ini.with_extension("mora-backup.ini");
        fs::write(&ini, "Keep current settings").unwrap();
        fs::write(&backup, "Keep previous backup").unwrap();

        let mut open = false;
        let result = add_to_observed_install(&appdata, "file:///dock.html", CHAT, || {
            let running = open;
            open = true;
            (Ok(running), None)
        });
        let kept_ini = fs::read_to_string(ini).unwrap();
        let kept_backup = fs::read_to_string(backup).unwrap();
        fs::remove_dir_all(appdata).unwrap();

        assert_eq!(result.unwrap(), AddResult::ObsOpen);
        assert_eq!(kept_ini, "Keep current settings");
        assert_eq!(kept_backup, "Keep previous backup");
    }

    #[test]
    fn adds_updates_and_preserves_other_docks_and_ini_keys() {
        let root = root();
        let global = root.join("global.ini");
        let other = json!({"title":"Other","url":"https://example.invalid","uuid":"other-id"});
        fs::write(&global, format!("[General]\r\nName=Streamer\r\n[BasicWindow]\r\nExtraBrowserDocks=[{other}]\r\nKeep=1\r\n")).unwrap();
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        let edited = fs::read_to_string(&global).unwrap();
        assert!(edited.contains("Name=Streamer\r\n"));
        assert!(edited.contains("Keep=1\r\n"));
        let json = edited
            .lines()
            .find_map(|line| line.strip_prefix("ExtraBrowserDocks="))
            .unwrap();
        let docks: Vec<Value> = serde_json::from_str(json).unwrap();
        assert_eq!(docks.len(), 2);
        assert_eq!(docks[0], other);
        assert_eq!(docks[1]["url"], "file:///dock.html?token=one");
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::AlreadyAdded
        );
        assert_eq!(
            add(&root, "file:///dock.html?token=two", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        let updated = fs::read_to_string(&global).unwrap();
        assert_eq!(updated.matches(DOCK_UUID).count(), 1);
        assert!(updated.contains("token=two"));
        assert_eq!(
            root.read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().to_string_lossy().contains("mora-backup"))
                .count(),
            2
        );
        // The first backup holds the file from before Mora; the next one, the one it changed.
        let first = fs::read_to_string(global.with_extension("mora-backup.ini")).unwrap();
        assert!(first.contains("Name=Streamer") && !first.contains("token="));
        assert!(
            fs::read_to_string(global.with_extension("mora-backup-2.ini"))
                .unwrap()
                .contains("token=one")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn chooses_user_ini_and_refuses_running_obs_or_a_failed_replace() {
        let root = root();
        let global = root.join("global.ini");
        let user = root.join("user.ini");
        fs::write(&global, "[BasicWindow]\nExtraBrowserDocks=[]\n").unwrap();
        fs::write(&user, "[General]\nKeep=yes\n").unwrap();
        assert_eq!(ini_path(&root), user);
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(true)).unwrap(),
            AddResult::ObsOpen
        );
        assert_eq!(fs::read_to_string(&user).unwrap(), "[General]\nKeep=yes\n");
        assert!(add_with(
            &root,
            "file:///dock.html?token=one",
            CHAT,
            || Ok(false),
            |_, _| Err(io::Error::other("fixture failure"))
        )
        .is_err());
        assert_eq!(fs::read_to_string(&user).unwrap(), "[General]\nKeep=yes\n");
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        assert_eq!(
            fs::read_to_string(&global).unwrap(),
            "[BasicWindow]\nExtraBrowserDocks=[]\n"
        );
        assert!(fs::read_to_string(&user)
            .unwrap()
            .contains("ExtraBrowserDocks="));
        // A current dock needs no write, so OBS may stay open; a changed link still waits.
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(true)).unwrap(),
            AddResult::AlreadyAdded
        );
        assert_eq!(
            add(&root, "file:///dock.html?token=two", CHAT, || Ok(true)).unwrap(),
            AddResult::ObsOpen
        );
        assert!(fs::read_to_string(&user).unwrap().contains("token=one"));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn obs_rewritten_and_hand_added_entries_merge_into_one_dock() {
        // OBS 30.2.3 was observed saving the id without dashes after a clean exit; the
        // next Add then appended a second "Mora chat". A hand-added dock for the same page
        // with a random id must merge too, while unrelated docks stay.
        let root = root();
        let global = root.join("global.ini");
        let page = "file:///C:/Users/A/AppData/Roaming/com.mora.app/dock.html";
        let other = json!({"title":"Other","url":"https://example.invalid","uuid":"other-id"});
        let docks = json!([
            {"title":"Mora chat","url":format!("{page}?token=old"),"uuid":"b46326ce956f4e909ef2ea01ce13a7bb"},
            other,
            {"title":"Mora chat","url":format!("{page}?token=old"),"uuid":"{B46326CE-956F-4E90-9EF2-EA01CE13A7BB}"},
            {"title":"My chat","url":format!("{}?token=hand", page.to_uppercase()),"uuid":"1234"},
        ]);
        fs::write(
            &global,
            format!("[BasicWindow]\nExtraBrowserDocks={docks}\n"),
        )
        .unwrap();
        let fresh = format!("{page}?token=new");
        assert_eq!(
            add(&root, &fresh, CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        let text = fs::read_to_string(&global).unwrap();
        let saved: Vec<Value> = serde_json::from_str(
            text.lines()
                .find_map(|line| line.strip_prefix("ExtraBrowserDocks="))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            saved,
            vec![
                json!({"title":"Mora chat","url":fresh,"uuid":DOCK_UUID}),
                other
            ]
        );
        // Unchanged after that, even with OBS open.
        assert_eq!(
            add(&root, &fresh, CHAT, || Ok(true)).unwrap(),
            AddResult::AlreadyAdded
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn the_viewers_dock_sits_beside_the_chat_dock() {
        let root = root();
        let path = root.join("global.ini");
        fs::write(&path, "").unwrap();
        let chat = "file:///data/dock.html?token=one";
        let viewers = "file:///data/viewers.html?token=one";
        assert_eq!(
            add(&root, chat, CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        assert_eq!(
            presence(&root, viewers, VIEWERS).unwrap(),
            Presence::Missing
        );
        assert_eq!(
            add(&root, viewers, VIEWERS, || Ok(false)).unwrap(),
            AddResult::Added
        );
        assert_eq!(presence(&root, chat, CHAT).unwrap(), Presence::Current);
        assert_eq!(
            presence(&root, viewers, VIEWERS).unwrap(),
            Presence::Current
        );
        assert_eq!(
            add(&root, viewers, VIEWERS, || Ok(true)).unwrap(),
            AddResult::AlreadyAdded
        );
        let text = fs::read_to_string(path).unwrap();
        let docks: Vec<Value> = serde_json::from_str(&ini_unescape(
            text.lines().nth(1).unwrap().split_once('=').unwrap().1,
        ))
        .unwrap();
        assert_eq!(
            docks,
            vec![
                json!({"title":crate::flavour::DOCK_TITLE,"url":chat,"uuid":DOCK_UUID}),
                json!({"title":crate::flavour::VIEWERS_DOCK_TITLE,"url":viewers,"uuid":crate::flavour::VIEWERS_DOCK_UUID}),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn empty_ini_gets_one_basic_window_dock() {
        let root = root();
        let path = root.join("global.ini");
        fs::write(&path, "").unwrap();
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        let text = fs::read_to_string(path).unwrap();
        assert!(text.starts_with("[BasicWindow]\nExtraBrowserDocks="));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn appending_to_a_crlf_basic_window_preserves_other_lines() {
        let root = root();
        let path = root.join("global.ini");
        fs::write(
            &path,
            "[General]\r\nOther=keep\r\n[BasicWindow]\r\nTheme=dark\r\n",
        )
        .unwrap();
        add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap();
        let edited = fs::read_to_string(&path).unwrap();
        assert!(edited.starts_with("[General]\r\nOther=keep\r\n[BasicWindow]\r\nTheme=dark\r\n"));
        assert!(!edited.contains("\r\r\n"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn obs_escaped_dock_lists_are_read_and_written_in_obs_form() {
        // OBS saves `{"title":"Say \"hi\""}` as `{"title":"Say \\"hi\\""}` (libobs escapes `\`).
        // Read raw, that is invalid JSON and Add failed with "OBS dock list is unreadable."
        let root = root();
        let path = root.join("user.ini");
        let other =
            json!({"title":"Say \"hi\"","url":"https://example.invalid/a\\b","uuid":"other"});
        let saved = serde_json::to_string(&json!([other]))
            .unwrap()
            .replace('\\', "\\\\");
        fs::write(&path, format!("[BasicWindow]\nExtraBrowserDocks={saved}\n")).unwrap();
        assert_eq!(
            add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        let line = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("ExtraBrowserDocks=").map(str::to_owned))
            .unwrap();
        // libobs unescapes on load, so the stored form must parse only after unescaping.
        assert!(line.contains(r#"Say \\"hi\\""#));
        let docks: Vec<Value> = serde_json::from_str(&ini_unescape(&line)).unwrap();
        assert_eq!(docks[0], other);
        assert_eq!(docks[1]["uuid"], DOCK_UUID);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn presence_reads_without_writing_and_tells_current_from_outdated() {
        let root = root();
        let path = root.join("user.ini");
        assert_eq!(
            presence(&root, "file:///dock.html?token=one", CHAT).unwrap(),
            Presence::Missing
        );
        fs::write(&path, "[BasicWindow]\nExtraBrowserDocks=[]\n").unwrap();
        assert_eq!(
            presence(&root, "file:///dock.html?token=one", CHAT).unwrap(),
            Presence::Missing
        );
        add(&root, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap();
        let written = fs::read(&path).unwrap();
        assert_eq!(
            presence(&root, "file:///dock.html?token=one", CHAT).unwrap(),
            Presence::Current
        );
        assert_eq!(
            presence(&root, "file:///dock.html?token=two", CHAT).unwrap(),
            Presence::Outdated
        );
        assert_eq!(fs::read(&path).unwrap(), written);
        fs::remove_dir_all(root).unwrap();
    }

    /// `<root>/bin/64bit/obs64.exe`, as the OBS zip and installer lay it out.
    fn obs_install() -> (PathBuf, PathBuf) {
        let root = root();
        let bin = root.join("bin").join("64bit");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("obs64.exe");
        fs::write(&exe, b"").unwrap();
        (root, exe)
    }

    #[test]
    fn portable_obs_is_found_by_marker_or_its_own_config_folder() {
        let (install, exe) = obs_install();
        assert_eq!(
            portable_config(&exe),
            None,
            "an installed OBS uses %APPDATA%"
        );
        fs::write(install.join("portable_mode.txt"), b"").unwrap();
        assert_eq!(portable_config(&exe), Some(install.join("config")));
        fs::remove_file(install.join("portable_mode.txt")).unwrap();
        // Started with --portable: no marker, but OBS made its settings beside itself.
        fs::create_dir_all(install.join("config").join("obs-studio")).unwrap();
        assert_eq!(portable_config(&exe), Some(install.join("config")));
        assert_eq!(portable_config(Path::new("obs64.exe")), None);
        fs::remove_dir_all(install).unwrap();
    }

    #[test]
    fn a_portable_obs_gets_the_dock_and_appdata_is_left_alone() {
        // A streamer with a portable OBS and an old installed OBS's settings: Mora used to
        // write the old settings, report success, and the dock never reached their OBS.
        let (install, exe) = obs_install();
        fs::write(install.join("obs_portable_mode"), b"").unwrap();
        let portable = install.join("config").join("obs-studio");
        fs::create_dir_all(&portable).unwrap();
        fs::write(
            portable.join("user.ini"),
            "[BasicWindow]\nExtraBrowserDocks=[]\n",
        )
        .unwrap();
        // A portable OBS ignores [Locations], so a moved folder named there must not win.
        fs::write(
            portable.join("global.ini"),
            format!(
                "[Locations]\nConfiguration={}\n",
                install.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        let appdata = root();
        let installed = appdata.join("obs-studio");
        fs::create_dir(&installed).unwrap();
        fs::write(
            installed.join("user.ini"),
            "[BasicWindow]\nExtraBrowserDocks=[]\n",
        )
        .unwrap();

        let target = settings_root(&appdata, Some(&exe));
        assert_eq!(target, portable);
        assert_eq!(
            add(&target, "file:///dock.html?token=one", CHAT, || Ok(false)).unwrap(),
            AddResult::Added
        );
        assert!(fs::read_to_string(portable.join("user.ini"))
            .unwrap()
            .contains(DOCK_UUID));
        assert_eq!(
            fs::read_to_string(installed.join("user.ini")).unwrap(),
            "[BasicWindow]\nExtraBrowserDocks=[]\n"
        );
        assert_eq!(
            presence(&target, "file:///dock.html?token=one", CHAT).unwrap(),
            Presence::Current
        );
        // Without a known OBS, or with an installed one, the %APPDATA% settings stay the target.
        assert_eq!(settings_root(&appdata, None), installed);
        fs::remove_file(install.join("obs_portable_mode")).unwrap();
        fs::remove_dir_all(install.join("config")).unwrap();
        assert_eq!(settings_root(&appdata, Some(&exe)), installed);
        fs::remove_dir_all(install).unwrap();
        fs::remove_dir_all(appdata).unwrap();
    }

    #[test]
    fn the_last_seen_obs_is_kept_only_when_it_is_a_real_obs64() {
        let (install, exe) = obs_install();
        let memory = install.join("obs-location.json");
        assert_eq!(recall(&memory), None);
        remember(&memory, &exe);
        assert_eq!(recall(&memory), Some(exe.clone()));
        let stamp = fs::metadata(&memory).unwrap().modified().unwrap();
        remember(&memory, &exe);
        assert_eq!(
            fs::metadata(&memory).unwrap().modified().unwrap(),
            stamp,
            "unchanged path, no write"
        );
        let other = install.join("notepad.exe");
        fs::write(&other, b"").unwrap();
        remember(&memory, &other);
        remember(&memory, Path::new("obs64.exe"));
        assert_eq!(
            recall(&memory),
            Some(exe.clone()),
            "only an absolute, existing obs64.exe"
        );
        fs::write(
            &memory,
            serde_json::to_vec(&json!({"obs64": other})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            recall(&memory),
            None,
            "a hand-edited path to another program is ignored"
        );
        fs::write(&memory, b"{broken").unwrap();
        assert_eq!(recall(&memory), None);
        fs::remove_file(&exe).unwrap();
        remember(&memory, &exe);
        assert_eq!(recall(&memory), None, "a removed OBS is forgotten");
        fs::remove_dir_all(install).unwrap();
    }

    #[test]
    fn config_root_follows_obs_configuration_location_only_when_it_exists() {
        let appdata = root();
        let moved = root();
        assert_eq!(config_root(&appdata), appdata.join("obs-studio"));
        fs::create_dir(appdata.join("obs-studio")).unwrap();
        let global = appdata.join("obs-studio/global.ini");
        // OBS writes Windows paths with escaped backslashes.
        let escaped = moved.to_string_lossy().replace('\\', "\\\\");
        fs::write(
            &global,
            format!(
                "\u{feff}[General]\nConfiguration=wrong\n[Locations]\nConfiguration={escaped}\n"
            ),
        )
        .unwrap();
        assert_eq!(config_root(&appdata), moved.join("obs-studio"));
        fs::write(
            &global,
            "[Locations]\nConfiguration=Z:\\\\no\\\\such\\\\mora\\\\path\n",
        )
        .unwrap();
        assert_eq!(config_root(&appdata), appdata.join("obs-studio"));
        fs::remove_dir_all(appdata).unwrap();
        fs::remove_dir_all(moved).unwrap();
    }
}
