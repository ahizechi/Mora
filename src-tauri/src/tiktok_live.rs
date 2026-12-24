//! TikTok LIVE through Streamlabs. The provider client compiles with the default
//! `streamlabs-tiktok` feature; a `--no-default-features` build keeps the
//! saved-output types and refuses every managed command.
use serde::{Deserialize, Serialize};

#[cfg(feature = "streamlabs-tiktok")]
mod managed;
#[cfg(feature = "streamlabs-tiktok")]
pub use managed::Service;
#[cfg(not(feature = "streamlabs-tiktok"))]
mod unavailable;
#[cfg(not(feature = "streamlabs-tiktok"))]
pub use unavailable::Service;

/// Shown when the managed service is absent from this process.
#[cfg(feature = "streamlabs-tiktok")]
pub const MISSING: &str =
    "TikTok secure storage is unavailable. Restart Mora after checking Windows Credential Manager.";
#[cfg(not(feature = "streamlabs-tiktok"))]
pub const MISSING: &str =
    "TikTok through Streamlabs isn't included in this build. Remove this output and add TikTok with a stream key.";

/// The Windows Credential Manager account of the Streamlabs connection.
pub(crate) const ACCOUNT: &str = "tiktok-managed-v1";

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub title: String,
    pub category: String,
    pub game: String,
    pub adults_only: bool,
}

// The provider's category is an opaque form value. The empty ID selects Other.
fn valid_game(game: &str, category: &str) -> bool {
    game.len() <= 160
        && !game.chars().any(char::is_control)
        && category.len() <= 80
        && !category.chars().any(char::is_control)
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty()
            || self.title.chars().count() > 140
            || self.title.chars().any(char::is_control)
        {
            return Err("Enter a title of 1–140 characters on one line.".into());
        }
        if !valid_game(&self.game, &self.category) {
            return Err("Choose a TikTok game.".into());
        }
        Ok(())
    }
}
#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub username: Option<String>,
    pub can_be_live: Option<bool>,
    pub phase: &'static str,
    pub needs_recovery: bool,
    pub error: Option<String>,
    pub encrypted: Option<bool>,
}
#[derive(Deserialize, Serialize)]
pub struct Category {
    pub full_name: String,
    pub game_mask_id: String,
}

const LIVE_CENTER_URL: &str = "https://livecenter.tiktok.com/replay?lang=en";

pub fn access_help_url(kind: &str) -> Option<&'static str> {
    match kind {
        "live_center" => Some(LIVE_CENTER_URL),
        "apply" => Some("https://www.tiktok.com/falcon/live_g/live_access_pc_apply/intro/index.html?id=GL6399433079641606942&lang=en-US"),
        "guide" => Some("https://streamlabs.com/content-hub/post/how-to-go-live-on-tiktok"),
        _ => None,
    }
}

// unit: TikTok Live Center navigation allowlist; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::access_help_url;

    #[test]
    fn live_center_opens_only_the_bundled_destination() {
        assert_eq!(
            access_help_url("live_center"),
            Some("https://livecenter.tiktok.com/replay?lang=en")
        );
        assert_eq!(access_help_url("https://example.invalid"), None);
        assert_eq!(access_help_url("unknown"), None);
    }
}
