//! Provider identity metadata is untrusted. Only these roles and RGB colours reach either view.
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Broadcaster,
    Moderator,
    LeadModerator,
    Vip,
    Subscriber,
    Founder,
    Verified,
    Member,
    Gifter,
    Og,
    Bits,
    Staff,
    Admin,
    Turbo,
    Premium,
    Artist,
    Prediction,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Badge {
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing)]
    pub set_id: Option<String>,
    #[serde(skip_serializing)]
    pub version: Option<String>,
}

#[derive(Clone)]
pub(super) struct Art {
    pub months: u16,
    pub image: String,
}

impl Badge {
    fn new(kind: Kind, value: Option<u16>) -> Self {
        Self {
            kind,
            value,
            image: None,
            title: None,
            set_id: None,
            version: None,
        }
    }
}

pub(super) fn colour(raw: &str) -> Option<String> {
    (raw.len() == 7 && raw.starts_with('#') && raw[1..].bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| raw.to_ascii_lowercase())
}

fn months(raw: &str) -> Option<u16> {
    raw.parse::<u16>().ok().filter(|v| *v <= 1200)
}

pub(super) fn twitch(badges: &str, info: &str) -> Vec<Badge> {
    let subscriber_months = info
        .split(',')
        .find_map(|item| item.strip_prefix("subscriber/").and_then(months));
    badges
        .split(',')
        .take(12)
        .filter_map(|item| {
            let (kind, value) = item.split_once('/')?;
            let role = twitch_kind(kind)?;
            let parsed = if role == Kind::Subscriber {
                subscriber_months.or_else(|| months(value))
            } else if role == Kind::Bits {
                months(value)
            } else {
                None
            };
            let mut badge = Badge::new(role, parsed);
            badge.set_id = Some(kind.into());
            if value.len() <= 32
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                badge.version = Some(value.into());
            }
            Some(badge)
        })
        .take(6)
        .collect()
}

pub(super) fn twitch_kind(set: &str) -> Option<Kind> {
    Some(match set {
        "broadcaster" => Kind::Broadcaster,
        "moderator" => Kind::Moderator,
        "lead_moderator" => Kind::LeadModerator,
        "vip" => Kind::Vip,
        "subscriber" => Kind::Subscriber,
        "founder" => Kind::Founder,
        "verified" | "partner" => Kind::Verified,
        "bits" | "bits-leader" => Kind::Bits,
        "sub-gifter" | "sub-gift-leader" => Kind::Gifter,
        "staff" => Kind::Staff,
        "admin" | "global_mod" => Kind::Admin,
        "turbo" => Kind::Turbo,
        "premium" => Kind::Premium,
        "artist" => Kind::Artist,
        "predictions" => Kind::Prediction,
        _ => return None,
    })
}

pub(super) fn kick(sender: &Value) -> (Option<String>, Vec<Badge>) {
    let color = sender["identity"]["color"].as_str().and_then(colour);
    let mut badges = Vec::new();
    if let Some(items) = sender["identity"]["badges"].as_array() {
        for item in items.iter().take(12) {
            let kind = match item["type"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "broadcaster" => Kind::Broadcaster,
                "moderator" => Kind::Moderator,
                "vip" => Kind::Vip,
                "subscriber" => Kind::Subscriber,
                "founder" => Kind::Founder,
                "verified" => Kind::Verified,
                "og" => Kind::Og,
                "gifter" => Kind::Gifter,
                _ => continue,
            };
            let value = if kind == Kind::Subscriber {
                item["count"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n <= 1200)
                    .or_else(|| item["text"].as_str().and_then(months))
            } else {
                None
            };
            badges.push(Badge::new(kind, value));
            if badges.len() == 6 {
                break;
            }
        }
    }
    (color, badges)
}

pub(super) fn youtube(author: &Value) -> Vec<Badge> {
    let mut badges = Vec::new();
    for (field, role) in [
        ("isChatOwner", Kind::Broadcaster),
        ("isChatModerator", Kind::Moderator),
        ("isChatSponsor", Kind::Member),
        ("isVerified", Kind::Verified),
    ] {
        if author[field].as_bool() == Some(true) {
            badges.push(Badge::new(role, None));
        }
    }
    badges
}

// unit: provider identity metadata parsing.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn twitch_lead_moderators_keep_wire_identity_and_subscription() {
        let badges = twitch("lead_moderator/1,subscriber/6", "");
        assert_eq!(badges.len(), 2);
        assert_eq!(badges[0].kind, Kind::LeadModerator);
        assert_eq!(
            serde_json::to_value(badges[0].kind).unwrap(),
            "lead_moderator"
        );
        assert_eq!(badges[0].set_id.as_deref(), Some("lead_moderator"));
        assert_eq!(badges[0].version.as_deref(), Some("1"));
        assert_eq!(badges[1].kind, Kind::Subscriber);
        assert_eq!(badges[1].value, Some(6));
    }

    #[test]
    fn only_bounded_known_identity_metadata_survives() {
        assert_eq!(colour("#A0b1CC"), Some("#a0b1cc".into()));
        assert_eq!(colour("red;url(https://bad)"), None);
        let t = twitch(
            "moderator/1,subscriber/6,untrusted/https://bad",
            "subscriber/36",
        );
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].value, Some(36));
        let (c, k) = kick(
            &json!({"identity":{"color":"#32AA11","badges":[{"type":"subscriber","count":24,"text":"<img>"},{"type":"html","text":"<script>"}]}}),
        );
        assert_eq!(c.as_deref(), Some("#32aa11"));
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].value, Some(24));
        assert_eq!(
            youtube(&json!({"isChatOwner":true,"isChatModerator":true,"isVerified":true})).len(),
            3
        );
    }
}
