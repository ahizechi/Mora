//! Points the streamer's OBS profile at Mora: Settings → Stream → Custom, Mora's server and key.
//! OBS reads the profile once at startup and keeps it in memory, so Mora writes only while OBS
//! is closed, after backing the files up beside them.
use super::obs_dock::{
    back_up, ini_path, ini_value, ini_with, located, portable_config, AddResult,
};
use crate::files::atomic_replace;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const NO_PROFILE: &str = "Mora found no OBS profile. Open OBS once, close it, then try again.";
const UNREADABLE: &str = "Could not read OBS settings.";
const UNWRITABLE: &str = "Could not update OBS settings.";

/// Mora's side of the connection, as the panel shows it.
pub struct Target {
    pub server: String,
    pub key: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// OBS already sends to Mora.
    pub current: bool,
    /// The profile's name as OBS shows it.
    pub profile: String,
    /// OBS offers its Twitch VOD Track while it sends to Mora.
    pub vod_track: bool,
}

/// OBS shows and sends its Twitch VOD Track to a custom server only with this setting
/// (`AdvancedOutput::VodTrackMixerIdx`, `OBSBasicSettings::UpdateVodTrackSetting`), which it has
/// no control for. The streamer still turns the track itself on in Output settings.
const VOD_TRACK: (&str, &str) = ("General", "EnableCustomServerVodTrack");

fn offers_vod_track(settings: &str) -> bool {
    // As `config_get_bool` reads it.
    ini_value(settings, VOD_TRACK.0, VOD_TRACK.1).is_some_and(|value| {
        value.eq_ignore_ascii_case("true") || value.parse::<u64>().is_ok_and(|n| n != 0)
    })
}

/// Where OBS keeps what Mora sets up.
struct Found {
    /// `user.ini`, or `global.ini` before OBS 31, and its text.
    settings: PathBuf,
    settings_text: String,
    profile: PathBuf,
}

/// OBS's own settings and the folder of the profile it opens next. `[Locations] Profiles` can move the profiles
/// (`OBSApp::InitGlobalConfig`); a portable OBS always keeps them in its own config folder.
fn find(appdata: &Path, obs_exe: Option<&Path>) -> Result<Found, String> {
    let (settings, profiles) = match obs_exe.and_then(portable_config) {
        Some(config) => {
            let root = config.join("obs-studio");
            (root.clone(), root)
        }
        None => {
            let default = appdata.join("obs-studio");
            let global = fs::read_to_string(default.join("global.ini")).unwrap_or_default();
            let root = |key| {
                ini_value(&global, "Locations", key)
                    .and_then(|value| located(&value))
                    .unwrap_or_else(|| default.clone())
            };
            (root("Configuration"), root("Profiles"))
        }
    };
    let settings = ini_path(&settings);
    let ini = fs::read_to_string(&settings).map_err(|_| NO_PROFILE)?;
    let name = ini_value(&ini, "Basic", "ProfileDir").unwrap_or_else(|| "Untitled".into());
    // The value names one folder; anything else would leave OBS's profiles.
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(NO_PROFILE.into());
    }
    let dir = profiles.join("basic").join("profiles").join(name);
    if dir.join("basic.ini").is_file() {
        Ok(Found {
            settings,
            settings_text: ini,
            profile: dir,
        })
    } else {
        Err(NO_PROFILE.into())
    }
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UNREADABLE.into()),
    }
}

fn sends_to(service: &Value, target: &Target) -> bool {
    let server = |value: &str| {
        value
            .trim()
            .trim_end_matches('/')
            .replace("//localhost", "//127.0.0.1")
    };
    let settings = &service["settings"];
    service["type"] == "rtmp_custom"
        && settings["server"].as_str().map(server) == Some(server(&target.server))
        && settings["key"].as_str() == Some(&target.key)
        && settings["use_auth"].as_bool() != Some(true)
}

/// `basic.ini` without a connected account. OBS clears it when Custom is chosen
/// (`OBSBasicSettings::ServiceChanged`, `Auth::Save`); left in place, the account would load
/// again and could replace the key.
fn without_account(ini: &str) -> Option<String> {
    ini_value(ini, "Auth", "Type").filter(|kind| !kind.is_empty())?;
    let mut inside = false;
    Some(
        ini.split_inclusive('\n')
            .filter(|line| {
                let trimmed = line.trim().trim_start_matches('\u{feff}');
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    inside = trimmed.eq_ignore_ascii_case("[Auth]");
                    return true;
                }
                !(inside
                    && trimmed
                        .split_once('=')
                        .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("Type")))
            })
            .collect(),
    )
}

fn load(dir: &Path) -> Result<(Value, String, String), String> {
    let service = read(&dir.join("service.json"))?
        .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
        .unwrap_or(Value::Null);
    let basic = read(&dir.join("basic.ini"))?.ok_or(NO_PROFILE)?;
    let profile = ini_value(&basic, "General", "Name")
        .filter(|name| !name.is_empty())
        .or_else(|| dir.file_name()?.to_str().map(str::to_owned))
        .unwrap_or_default();
    Ok((service, basic, profile))
}

/// Read-only, so safe while OBS runs.
pub(super) fn status(
    appdata: &Path,
    obs_exe: Option<&Path>,
    target: &Target,
) -> Result<Status, String> {
    let found = find(appdata, obs_exe)?;
    let (service, basic, profile) = load(&found.profile)?;
    Ok(Status {
        current: sends_to(&service, target) && without_account(&basic).is_none(),
        profile,
        vod_track: offers_vod_track(&found.settings_text),
    })
}

/// `observe` reports whether OBS runs and which OBS it is, like the dock's Add to OBS.
pub(super) fn set_up(
    appdata: &Path,
    target: &Target,
    mut observe: impl FnMut() -> (Result<bool, String>, Option<PathBuf>),
) -> Result<AddResult, String> {
    let (running, exe) = observe();
    let Found {
        settings,
        settings_text,
        profile: dir,
    } = find(appdata, exe.as_deref())?;
    let (service, basic, _) = load(&dir)?;
    let points_here = sends_to(&service, target);
    let account = without_account(&basic);
    let vod_track = offers_vod_track(&settings_text);
    if points_here && account.is_none() && vod_track {
        return Ok(AddResult::AlreadyAdded);
    }
    // Recheck immediately before writing: OBS may have opened while the profile was read.
    if running? || observe().0? {
        return Ok(AddResult::ObsOpen);
    }
    // The service first: if a later write fails, OBS still has its account and this can run again.
    if !points_here {
        let path = dir.join("service.json");
        // Keep the streamer's own service in the backup when only Mora's key has changed.
        let mora = service["settings"]["server"].as_str() == Some(&target.server);
        if path.exists() && !mora {
            back_up(&path)?;
        }
        let service = json!({
            "type": "rtmp_custom",
            "settings": {
                "server": target.server,
                "key": target.key,
                "use_auth": false,
                "bwtest": false,
            },
        });
        let text = serde_json::to_vec_pretty(&service).map_err(|_| UNWRITABLE)?;
        atomic_replace(&path, &text).map_err(|_| UNWRITABLE)?;
    }
    if let Some(basic) = account {
        back_up(&dir.join("basic.ini"))?;
        atomic_replace(&dir.join("basic.ini"), basic.as_bytes()).map_err(|_| UNWRITABLE)?;
    }
    if !vod_track {
        // OBS rewrites this file as it opens and closes, and the writes above took time.
        if observe().0? {
            return Ok(AddResult::ObsOpen);
        }
        let settings_text = read(&settings)?.ok_or(UNREADABLE)?;
        back_up(&settings)?;
        let text = ini_with(&settings_text, VOD_TRACK.0, VOD_TRACK.1, "true");
        atomic_replace(&settings, text.as_bytes()).map_err(|_| UNWRITABLE)?;
    }
    Ok(AddResult::Added)
}

// unit: OBS profiles in disposable folders; the real path is the streamer's own OBS.
#[cfg(test)]
mod tests {
    use super::*;

    const TWITCH: &str = r#"{"type":"rtmp_common","settings":{"service":"Twitch","server":"auto","key":"platform-key"}}"#;

    struct Obs(PathBuf);
    impl Obs {
        fn new(auth: &str) -> Self {
            let appdata = std::env::temp_dir().join(format!(
                "mora-obs-stream-{}",
                streamshift_relay::gen_publish_token()
            ));
            let profile = appdata.join("obs-studio/basic/profiles/Main_show");
            fs::create_dir_all(&profile).unwrap();
            fs::write(
                appdata.join("obs-studio/user.ini"),
                "\u{feff}[Basic]\r\nProfile=Main show\r\nProfileDir=Main_show\r\n",
            )
            .unwrap();
            fs::write(
                profile.join("basic.ini"),
                format!(
                    "\u{feff}[General]\r\nName=Main show\r\n\r\n{auth}[Video]\r\nType=keep\r\n"
                ),
            )
            .unwrap();
            fs::write(profile.join("service.json"), TWITCH).unwrap();
            Self(appdata)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0
                .join("obs-studio/basic/profiles/Main_show")
                .join(name)
        }
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.file(name)).unwrap()
        }
    }
    impl Drop for Obs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn target(key: &str) -> Target {
        Target {
            server: "rtmp://127.0.0.1:1935/live".into(),
            key: key.into(),
        }
    }
    fn closed() -> (Result<bool, String>, Option<PathBuf>) {
        (Ok(false), None)
    }

    #[test]
    fn points_the_open_profile_at_mora_and_keeps_the_old_service() {
        let obs = Obs::new("[Auth]\r\nType=YouTube - RTMPS\r\n\r\n");
        let before = status(&obs.0, None, &target("one")).unwrap();
        assert_eq!(before.profile, "Main show");
        assert!(!before.current);

        assert_eq!(
            set_up(&obs.0, &target("one"), closed).unwrap(),
            AddResult::Added
        );
        let service: Value = serde_json::from_str(&obs.read("service.json")).unwrap();
        assert_eq!(service["type"], "rtmp_custom");
        assert_eq!(service["settings"]["key"], "one");
        assert_eq!(service["settings"]["server"], "rtmp://127.0.0.1:1935/live");
        assert_eq!(
            obs.read("basic.ini"),
            "\u{feff}[General]\r\nName=Main show\r\n\r\n[Auth]\r\n\r\n[Video]\r\nType=keep\r\n",
            "only the connected account goes"
        );
        assert!(status(&obs.0, None, &target("one")).unwrap().current);
        assert_eq!(
            set_up(&obs.0, &target("one"), closed).unwrap(),
            AddResult::AlreadyAdded
        );

        // A new Mora key must not push the streamer's own service out of the backup.
        assert_eq!(
            set_up(&obs.0, &target("two"), closed).unwrap(),
            AddResult::Added
        );
        assert_eq!(obs.read("service.mora-backup.json"), TWITCH);

        // Nor may a later change of the streamer's own: both are kept.
        let kick = TWITCH.replace("Twitch", "Kick");
        fs::write(obs.file("service.json"), &kick).unwrap();
        assert_eq!(
            set_up(&obs.0, &target("two"), closed).unwrap(),
            AddResult::Added
        );
        assert_eq!(obs.read("service.mora-backup.json"), TWITCH);
        assert_eq!(obs.read("service.mora-backup-2.json"), kick);
    }

    /// Someone Mora already set up gets the Twitch VOD Track option without losing anything.
    #[test]
    fn set_up_adds_the_twitch_vod_track_option_to_obs() {
        let obs = Obs::new("");
        let settings = obs.0.join("obs-studio/user.ini");
        let added = |status: Status| (status.current, status.vod_track);
        let now = || added(status(&obs.0, None, &target("one")).unwrap());
        set_up(&obs.0, &target("one"), closed).unwrap();
        assert_eq!(now(), (true, true));

        for (before, after) in [
            (
                "\u{feff}[General]\r\nLanguage=en-US\r\n\r\n[Basic]\r\nProfileDir=Main_show\r\n",
                "\u{feff}[General]\r\nLanguage=en-US\r\n\r\nEnableCustomServerVodTrack=true\r\n[Basic]\r\nProfileDir=Main_show\r\n",
            ),
            (
                "[Basic]\nProfileDir=Main_show\n[General]\nenablecustomservervodtrack=false\nLast=1\n",
                "[Basic]\nProfileDir=Main_show\n[General]\nEnableCustomServerVodTrack=true\nLast=1\n",
            ),
            (
                "[General]\nEnableCustomServerVodTrack=false\n[Basic]\nProfileDir=Main_show\n[General]\nEnableCustomServerVodTrack=true\n",
                "[General]\nEnableCustomServerVodTrack=true\n[Basic]\nProfileDir=Main_show\n[General]\nEnableCustomServerVodTrack=true\n",
            ),
            (
                "\u{feff}[Basic]\r\nProfileDir=Main_show",
                "\u{feff}[Basic]\r\nProfileDir=Main_show\r\n[General]\r\nEnableCustomServerVodTrack=true\r\n",
            ),
        ] {
            fs::write(&settings, before).unwrap();
            let service = obs.read("service.json");
            assert_eq!(now(), (true, false));
            assert_eq!(
                set_up(&obs.0, &target("one"), || (Ok(true), None)).unwrap(),
                AddResult::ObsOpen
            );
            assert_eq!(fs::read_to_string(&settings).unwrap(), before);
            assert_eq!(
                set_up(&obs.0, &target("one"), closed).unwrap(),
                AddResult::Added
            );
            assert_eq!(fs::read_to_string(&settings).unwrap(), after);
            assert_eq!(obs.read("service.json"), service);
            assert_eq!(now(), (true, true));
            assert_eq!(
                set_up(&obs.0, &target("one"), closed).unwrap(),
                AddResult::AlreadyAdded
            );
        }
        assert!(
            obs.0.join("obs-studio/user.mora-backup.ini").is_file(),
            "the settings from before Mora are kept"
        );
        fs::write(
            &settings,
            "[General]\nEnableCustomServerVodTrack=1\n[Basic]\nProfileDir=Main_show\n",
        )
        .unwrap();
        assert_eq!(now(), (true, true), "OBS reads 1 as on");

        // OBS opening while Mora writes the profile keeps its own settings file.
        let before = "[Basic]\nProfileDir=Main_show\n";
        fs::write(&settings, before).unwrap();
        let mut calls = 0;
        let opening = || {
            calls += 1;
            (Ok(calls > 2), None)
        };
        assert_eq!(
            set_up(&obs.0, &target("two"), opening).unwrap(),
            AddResult::ObsOpen
        );
        assert_eq!(fs::read_to_string(&settings).unwrap(), before);
    }

    #[test]
    fn an_open_obs_is_never_edited() {
        let obs = Obs::new("");
        let open = || (Ok(true), None);
        assert_eq!(
            set_up(&obs.0, &target("one"), open).unwrap(),
            AddResult::ObsOpen
        );
        let mut calls = 0;
        let opening = || {
            calls += 1;
            (Ok(calls > 1), None)
        };
        assert_eq!(
            set_up(&obs.0, &target("one"), opening).unwrap(),
            AddResult::ObsOpen
        );
        let unknown = || (Err("Could not check whether OBS is open.".into()), None);
        assert!(set_up(&obs.0, &target("one"), unknown).is_err());
        assert_eq!(obs.read("service.json"), TWITCH);
        assert!(!obs.file("service.mora-backup.json").exists());
    }

    #[test]
    fn a_missing_or_escaping_profile_is_refused() {
        let obs = Obs::new("");
        let ini = obs.0.join("obs-studio/user.ini");
        for name in ["Gone", "..", "..\\\\Other", "C:\\\\Other", ""] {
            fs::write(&ini, format!("[Basic]\nProfileDir={name}\n")).unwrap();
            assert_eq!(
                set_up(&obs.0, &target("one"), closed).unwrap_err(),
                NO_PROFILE,
                "{name}"
            );
        }
        fs::remove_file(ini).unwrap();
        assert_eq!(
            status(&obs.0, None, &target("one")).unwrap_err(),
            NO_PROFILE
        );
    }

    #[test]
    fn profiles_moved_by_locations_and_portable_installs_are_found() {
        let obs = Obs::new("");
        let moved = obs.0.join("moved");
        fs::create_dir_all(moved.join("obs-studio/basic/profiles")).unwrap();
        fs::rename(
            obs.0.join("obs-studio/basic/profiles/Main_show"),
            moved.join("obs-studio/basic/profiles/Main_show"),
        )
        .unwrap();
        fs::write(
            obs.0.join("obs-studio/global.ini"),
            format!(
                "[Locations]\nProfiles={}\n",
                moved.to_str().unwrap().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        assert_eq!(
            status(&obs.0, None, &target("one")).unwrap().profile,
            "Main show"
        );

        let portable = obs.0.join("portable");
        let config = portable.join("config/obs-studio");
        fs::create_dir_all(config.join("basic/profiles/Untitled")).unwrap();
        fs::write(config.join("user.ini"), "[General]\n").unwrap();
        fs::write(
            config.join("basic/profiles/Untitled/basic.ini"),
            "[General]\nName=Portable\n",
        )
        .unwrap();
        let exe = portable.join("bin/64bit/obs64.exe");
        assert_eq!(
            status(&obs.0, Some(&exe), &target("one")).unwrap().profile,
            "Portable"
        );
    }
}
