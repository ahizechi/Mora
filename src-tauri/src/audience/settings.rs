use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

const KINDS: &[&str] = &[
    "twitch.msg",
    "twitch.sub",
    "twitch.gift",
    "twitch.bits",
    "twitch.raid",
    "twitch.announce",
    "youtube.msg",
    "youtube.superchat",
    "youtube.sticker",
    "youtube.member",
    "youtube.giftmember",
    "tiktok.msg",
    "tiktok.gift",
    "tiktok.like",
    "tiktok.follow",
    "tiktok.share",
    "tiktok.join",
    "kick.msg",
    "kick.sub",
    // Earlier releases offered a Kick gift filter; saved settings may still carry it.
    "kick.gift",
];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct FilterSet {
    pub kinds: BTreeMap<String, bool>,
    pub gift_min_coins: u64,
}
impl FilterSet {
    fn default_shown(key: &str) -> bool {
        !matches!(key, "tiktok.like" | "tiktok.join")
    }
    pub fn shown(&self, source: &str, kind: &str, coins: u64) -> bool {
        if kind == "gift" && source == "tiktok" && coins < self.gift_min_coins {
            return false;
        }
        let key = format!("{source}.{kind}");
        self.kinds
            .get(&key)
            .copied()
            .unwrap_or_else(|| Self::default_shown(&key))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ChatSettings {
    pub dock: FilterSet,
    pub on_stream: FilterSet,
    pub hide_bots: bool,
    pub hidden_people: Vec<String>,
    pub highlight_name: bool,
    pub highlight_words: Vec<String>,
    pub dock_text: String,
    pub emote_providers: BTreeMap<String, bool>,
    pub youtube_no_key: bool,
    /// Reader connections explicitly switched off. Channel names and credentials stay saved.
    pub disabled_sources: BTreeMap<String, bool>,
    /// Which platforms may appear in on-stream chat. A missing platform is selected.
    pub on_stream_sources: BTreeMap<String, bool>,
    /// While a Twitch output is enabled, show only Twitch chat on stream (Twitch's written
    /// simulcasting rules; enforcement was paused in 2026 but the rule was not withdrawn).
    pub follow_twitch_rules: bool,
    /// Omit platform logos from on-stream chat (TikTok limits pointing viewers elsewhere).
    pub hide_marks_on_stream: bool,
    /// Chat on stream is switched on. Restored at startup so the OBS Browser source keeps
    /// working after Mora restarts.
    pub on_stream_enabled: bool,
    pub on_stream_port: Option<u16>,
    /// "platform" or "original" names in chat. `None` until first chosen, so the panel can
    /// import the value older versions kept in browser storage.
    pub name_style: Option<String>,
    /// "dark" or "light" chat bubbles; `None` until first chosen.
    pub bubble_look: Option<String>,
    /// "dark" or "light" OBS chat dock; `None` until first chosen.
    pub dock_look: Option<String>,
}

/// Platforms in display order.
pub const PLATFORMS: [&str; 4] = ["twitch", "youtube", "tiktok", "kick"];

/// What on-stream chat may show. Mora sends one video to every output, so the rule follows
/// the services of the *enabled outputs*, not just the connected chats.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct StreamPolicy {
    /// Platforms whose chat reaches the on-stream overlay.
    pub allowed: Vec<&'static str>,
    /// Services of the enabled outputs, deduplicated.
    pub outputs: Vec<&'static str>,
    /// A Twitch output is enabled and Twitch's written rule is being followed.
    pub twitch_rule: bool,
    /// A Twitch output is enabled and other platforms' chat still shows on stream.
    pub mixed_on_twitch: bool,
    /// A TikTok output is enabled and other platforms' chat (or their logos) shows on stream.
    pub tiktok_reach_risk: bool,
}
impl Default for ChatSettings {
    fn default() -> Self {
        let mut on_stream = FilterSet::default();
        for kind in ["tiktok.follow", "tiktok.share"] {
            on_stream.kinds.insert(kind.into(), false);
        }
        Self {
            dock: FilterSet::default(),
            on_stream,
            hide_bots: false,
            hidden_people: vec![],
            highlight_name: true,
            highlight_words: vec![],
            dock_text: "M".into(),
            emote_providers: BTreeMap::new(),
            youtube_no_key: false,
            disabled_sources: BTreeMap::new(),
            on_stream_sources: BTreeMap::new(),
            follow_twitch_rules: true,
            hide_marks_on_stream: false,
            on_stream_enabled: false,
            on_stream_port: None,
            name_style: None,
            bubble_look: None,
            dock_look: None,
        }
    }
}
impl ChatSettings {
    /// Every offered kind with the value the filter applies, so the panel shows the
    /// effective choice without its own copy of the defaults.
    pub fn resolved(&self) -> Self {
        let mut settings = self.clone();
        for set in [&mut settings.dock, &mut settings.on_stream] {
            for key in KINDS.iter().filter(|key| **key != "kick.gift") {
                set.kinds
                    .entry((*key).into())
                    .or_insert_with(|| FilterSet::default_shown(key));
            }
        }
        settings
    }
    pub fn validate(mut self) -> Result<Self, &'static str> {
        for set in [&self.dock, &self.on_stream] {
            if set.gift_min_coins > 1_000_000
                || set.kinds.keys().any(|key| !KINDS.contains(&key.as_str()))
            {
                return Err("Choose valid chat event filters.");
            }
        }
        if !["S", "M", "L", "XL"].contains(&self.dock_text.as_str()) {
            return Err("Choose a dock text size.");
        }
        let one_of = |value: &Option<String>, allowed: [&str; 2]| {
            value
                .as_deref()
                .is_none_or(|value| allowed.contains(&value))
        };
        if !one_of(&self.name_style, ["platform", "original"])
            || !one_of(&self.bubble_look, ["dark", "light"])
            || !one_of(&self.dock_look, ["dark", "light"])
        {
            return Err("Choose a listed chat look.");
        }
        if self
            .emote_providers
            .keys()
            .any(|key| !["native", "7tv", "bttv", "ffz"].contains(&key.as_str()))
        {
            return Err("Choose valid emote providers.");
        }
        if self
            .on_stream_sources
            .keys()
            .any(|key| !PLATFORMS.contains(&key.as_str()))
        {
            return Err("Choose valid on-stream chat platforms.");
        }
        if self
            .disabled_sources
            .keys()
            .any(|key| !PLATFORMS.contains(&key.as_str()))
        {
            return Err("Choose a supported chat platform.");
        }
        if self.hidden_people.len() > 100 || self.highlight_words.len() > 100 {
            return Err("Keep each people and words list under 100 entries.");
        }
        for name in &mut self.hidden_people {
            *name = name.trim().trim_start_matches('@').to_lowercase();
            if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
                return Err("Enter usernames up to 40 characters.");
            }
        }
        self.hidden_people.sort();
        self.hidden_people.dedup();
        for word in &mut self.highlight_words {
            *word = word.trim().to_lowercase();
            if word.is_empty() || word.chars().count() > 40 || word.chars().any(char::is_control) {
                return Err("Enter words or phrases up to 40 characters.");
            }
        }
        self.highlight_words.sort();
        self.highlight_words.dedup();
        Ok(self)
    }
    pub fn source_selected(&self, source: &str) -> bool {
        self.on_stream_sources.get(source).copied().unwrap_or(true)
    }
    /// `outputs` are the services of the enabled outputs (see `egress::service_for_host`).
    /// `original_marks`: platform logos would render (Original names) unless hidden.
    pub fn stream_policy(&self, outputs: &[&'static str], original_marks: bool) -> StreamPolicy {
        let mut services: Vec<&'static str> = Vec::new();
        for service in outputs {
            if !services.contains(service) {
                services.push(service);
            }
        }
        let twitch_output = services.contains(&"twitch");
        let twitch_rule = twitch_output && self.follow_twitch_rules;
        let allowed: Vec<&'static str> = PLATFORMS
            .into_iter()
            .filter(|p| self.source_selected(p) && (!twitch_rule || *p == "twitch"))
            .collect();
        let others = |own: &str| allowed.iter().any(|p| *p != own);
        StreamPolicy {
            mixed_on_twitch: twitch_output && others("twitch"),
            tiktok_reach_risk: services.contains(&"tiktok")
                && (others("tiktok")
                    || (original_marks && !self.hide_marks_on_stream && !allowed.is_empty())),
            twitch_rule,
            allowed,
            outputs: services,
        }
    }
    pub fn hides(&self, login: &str) -> bool {
        let login = login.trim_start_matches('@').to_lowercase();
        self.hidden_people.iter().any(|name| name == &login)
            || (self.hide_bots
                && [
                    "nightbot",
                    "streamelements",
                    "streamlabs",
                    "moobot",
                    "fossabot",
                    "sery_bot",
                ]
                .contains(&login.as_str()))
    }
}

pub struct Store {
    path: Option<PathBuf>,
    load_failed: bool,
}
impl Store {
    pub fn new() -> Self {
        Self {
            path: None,
            load_failed: false,
        }
    }
    pub fn load(&mut self, path: PathBuf) -> ChatSettings {
        let settings = match std::fs::File::open(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ChatSettings::default())
            }
            Err(_) => Err(()),
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(64 * 1024)
                    .read_to_end(&mut bytes)
                    .map_err(drop)
                    .and_then(|_| {
                        if bytes.len() >= 64 * 1024 {
                            return Err(());
                        }
                        serde_json::from_slice::<ChatSettings>(&bytes).map_err(drop)
                    })
                    .and_then(|settings| settings.validate().map_err(drop))
            }
        };
        self.load_failed = settings.is_err();
        if self.load_failed {
            tracing::warn!(
                "chat settings could not be loaded; original file protected from writes"
            );
        }
        self.path = Some(path);
        settings.unwrap_or_default()
    }
    pub fn load_error(&self) -> Option<&'static str> {
        self.load_failed.then_some("Saved chat settings could not be loaded. The original file is unchanged. Repair chat-settings.json and restart Mora.")
    }
    pub fn save(&self, settings: &ChatSettings) -> Result<(), String> {
        if let Some(error) = self.load_error() {
            return Err(error.into());
        }
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        save(path, settings)
    }
}
fn save(path: &Path, settings: &ChatSettings) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().ok_or("Invalid app data location.")?)
        .map_err(|_| "Could not create chat settings folder.")?;
    let temp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(settings).map_err(|_| "Could not encode chat settings.")?;
    std::fs::write(&temp, bytes).map_err(|_| "Could not save chat settings.")?;
    std::fs::rename(temp, path).map_err(|_| "Could not replace chat settings.")?;
    Ok(())
}

// unit: unreadable and failed settings writes injected; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unreadable_settings_are_never_overwritten_by_defaults() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("chat-settings.json");
        for original in [
            b"{broken".to_vec(),
            br#"{"dock_text":"invalid"}"#.to_vec(),
            br#"{"future_setting":"preserve me"}"#.to_vec(),
            vec![b' '; 64 * 1024],
        ] {
            std::fs::write(&path, &original).unwrap();
            let mut store = Store::new();
            assert_eq!(store.load(path.clone()), ChatSettings::default());
            let result = store.save(&ChatSettings::default());
            assert!(result.is_err(), "a failed load must block saving defaults");
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert!(!path.with_extension("json.tmp").exists());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut store = Store::new();
        store.load(path.clone());
        assert!(store.save(&ChatSettings::default()).is_err());
        assert!(path.is_dir());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn settings_save_retries_keep_the_previous_file_until_success() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("chat-settings.json");
        let temporary = path.with_extension("json.tmp");
        let original = br#"{"hide_bots":true,"highlight_words":["caf\u00e9"]}"#;
        std::fs::write(&path, original).unwrap();
        let mut store = Store::new();
        let mut settings = store.load(path.clone());
        assert!(settings.hide_bots);
        assert_eq!(settings.highlight_words, vec!["café"]);
        settings.dock_text = "XL".into();
        std::fs::create_dir(&temporary).unwrap();
        assert!(store.save(&settings).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir(&temporary).unwrap();
        store.save(&settings).unwrap();
        assert_eq!(Store::new().load(path), settings);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn missing_settings_allow_a_first_save_and_a_repaired_file_can_reload() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        let path = folder.join("chat-settings.json");
        let mut store = Store::new();
        let mut settings = store.load(path.clone());
        settings.hide_bots = true;
        store.save(&settings).unwrap();
        assert_eq!(Store::new().load(path.clone()), settings);
        std::fs::write(&path, b"{broken").unwrap();
        store.load(path.clone());
        assert!(store.save(&settings).is_err());
        std::fs::write(&path, br#"{"hide_bots":true}"#).unwrap();
        let loaded = store.load(path.clone());
        store.save(&loaded).unwrap();
        assert!(Store::new().load(path).hide_bots);
        std::fs::remove_dir_all(folder).unwrap();
    }
    #[test]
    fn defaults_and_independent_filter_sets() {
        let settings = ChatSettings::default();
        assert!(!settings.dock.shown("tiktok", "like", 0));
        assert!(settings.dock.shown("tiktok", "follow", 0));
        assert!(!settings.on_stream.shown("tiktok", "follow", 0));
        assert!(settings.dock.shown("twitch", "msg", 0));
        let mut saved = settings.clone();
        saved.dock.kinds.insert("tiktok.like".into(), true);
        let resolved = saved.resolved();
        assert_eq!(resolved.dock.kinds.get("tiktok.like"), Some(&true));
        assert_eq!(resolved.dock.kinds.get("tiktok.join"), Some(&false));
        assert_eq!(resolved.dock.kinds.get("tiktok.follow"), Some(&true));
        assert_eq!(resolved.on_stream.kinds.get("tiktok.follow"), Some(&false));
        assert!(!resolved.dock.kinds.contains_key("kick.gift"));
        assert_eq!(resolved.clone().validate(), Ok(resolved));
    }
    #[test]
    fn stream_policy_follows_enabled_outputs() {
        let mut s = ChatSettings::default();
        // No Twitch output: every selected platform may show.
        let p = s.stream_policy(&["youtube", "kick"], false);
        assert_eq!(p.allowed, PLATFORMS.to_vec());
        assert!(!p.twitch_rule && !p.mixed_on_twitch && !p.tiktok_reach_risk);
        // A Twitch output with the written rule: Twitch only.
        let p = s.stream_policy(&["twitch", "youtube", "twitch"], false);
        assert_eq!(p.allowed, vec!["twitch"]);
        assert_eq!(p.outputs, vec!["twitch", "youtube"]);
        assert!(p.twitch_rule && !p.mixed_on_twitch);
        // Deselecting Twitch while the rule applies shows nothing rather than other chats.
        s.on_stream_sources.insert("twitch".into(), false);
        assert!(s.stream_policy(&["twitch"], false).allowed.is_empty());
        // Opting out of the rule: mixed chat is allowed and flagged.
        s.on_stream_sources.clear();
        s.follow_twitch_rules = false;
        let p = s.stream_policy(&["twitch"], false);
        assert_eq!(p.allowed.len(), 4);
        assert!(p.mixed_on_twitch && !p.twitch_rule);
        // TikTok output: other platforms or their logos risk reach.
        s.on_stream_sources = PLATFORMS
            .iter()
            .map(|p| (p.to_string(), *p == "tiktok"))
            .collect();
        assert!(!s.stream_policy(&["tiktok"], false).tiktok_reach_risk);
        assert!(s.stream_policy(&["tiktok"], true).tiktok_reach_risk);
        s.hide_marks_on_stream = true;
        assert!(!s.stream_policy(&["tiktok"], true).tiktok_reach_risk);
        // Old settings files load with the new defaults; unknown platforms are refused.
        let old: ChatSettings = serde_json::from_str(r#"{"dock_text":"M"}"#).unwrap();
        assert!(old.follow_twitch_rules && old.source_selected("kick"));
        let mut bad = ChatSettings::default();
        bad.on_stream_sources.insert("facebook".into(), true);
        assert!(bad.validate().is_err());
        let mut disabled = ChatSettings::default();
        disabled.disabled_sources.insert("unsupported".into(), true);
        assert!(disabled.validate().is_err());
    }
    #[test]
    fn hidden_people_and_validation() {
        let mut settings = ChatSettings {
            hidden_people: vec!["@NightBot".into()],
            ..Default::default()
        }
        .validate()
        .unwrap();
        assert!(settings.hides("nightbot"));
        assert!(settings.hides("@NIGHTBOT"));
        settings.hidden_people = vec!["x".repeat(41)];
        assert!(settings.validate().is_err());
    }
}
