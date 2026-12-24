use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Part {
    pub kind: &'static str,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub zero_width: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Part {
    pub fn text(value: impl Into<String>) -> Self {
        Self {
            kind: "text",
            text: value.into(),
            key: None,
            provider: None,
            zero_width: false,
        }
    }
    pub fn emote(name: &str, key: String) -> Self {
        Self {
            kind: "emote",
            text: name.into(),
            key: Some(key),
            provider: None,
            zero_width: false,
        }
    }
}

/// Native emote IDs are bounded, single CDN path components.
pub(super) fn valid_native_emote_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Twitch emote offsets count Unicode scalar values, including an astral emoji as one.
/// An invalid or overlapping range is ignored; no viewer text is lost.
pub fn twitch(text: &str, tag: &str) -> Vec<Part> {
    twitch_message(text, tag, "")
}

/// A Twitch chat message with its `emotes` and `gifs` tags. A GIF covers its caption (the
/// title Twitch puts in the text, such as "[Wave GIF by Someone]") and becomes a `gif` part
/// whose key is `gif:<url>` until the registry exchanges it for an image key.
pub fn twitch_message(text: &str, emotes: &str, gifs: &str) -> Vec<Part> {
    let chars: Vec<char> = text.chars().collect();
    let mut ranges = Vec::new();
    for group in emotes.split('/') {
        let Some((id, locations)) = group.split_once(':') else {
            continue;
        };
        if !valid_native_emote_id(id) {
            continue;
        }
        for location in locations.split(',') {
            let Some((start, end)) = location.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
                continue;
            };
            if start > end || end >= chars.len() {
                continue;
            }
            ranges.push((start, end + 1, "emote", format!("twitch:{id}")));
        }
    }
    for (start, end, url) in twitch_gifs(gifs) {
        if start <= end && end < chars.len() {
            ranges.push((start, end + 1, "gif", format!("gif:{url}")));
        }
    }
    ranges.sort_by_key(|(start, end, _, _)| (*start, *end));
    let mut result = Vec::new();
    let mut cursor = 0;
    for (start, end, kind, key) in ranges {
        if start < cursor {
            continue;
        }
        if start > cursor {
            result.push(Part::text(chars[cursor..start].iter().collect::<String>()));
        }
        let mut part = Part::emote(&chars[start..end].iter().collect::<String>(), key);
        part.kind = kind;
        result.push(part);
        cursor = end;
    }
    if cursor < chars.len() || result.is_empty() {
        result.push(Part::text(chars[cursor..].iter().collect::<String>()));
    }
    result
}

/// The IRC `gifs` tag: `<start>-<end>|<gif id>|<url>`, comma separated. A URL can itself
/// contain a comma, so only a comma followed by another `<start>-<end>|` starts a new GIF.
/// Malformed entries are skipped; the caption then stays as text.
fn twitch_gifs(tag: &str) -> Vec<(usize, usize, String)> {
    fn range(value: &str) -> Option<(usize, usize, &str)> {
        let (span, rest) = value.split_once('|')?;
        let (start, end) = span.split_once('-')?;
        Some((start.parse().ok()?, end.parse().ok()?, rest))
    }
    let mut entries: Vec<&str> = Vec::new();
    let mut from = 0;
    for (at, _) in tag.match_indices(',') {
        if range(&tag[at + 1..]).is_some() {
            entries.push(&tag[from..at]);
            from = at + 1;
        }
    }
    entries.push(&tag[from..]);
    entries
        .into_iter()
        .take(8)
        .filter_map(|entry| {
            let (start, end, rest) = range(entry)?;
            let (_id, url) = rest.split_once('|')?;
            (!url.is_empty() && url.len() <= 2048).then(|| (start, end, url.to_owned()))
        })
        .collect()
}

/// Kick embeds native emotes in the chat text. Malformed tokens remain literal text.
pub fn kick(text: &str) -> Vec<Part> {
    let mut result = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[emote:") {
        if start > 0 {
            result.push(Part::text(&rest[..start]));
        }
        let token = &rest[start..];
        if let Some(end) = token.find(']') {
            let inside = &token[7..end];
            if let Some((id, name)) = inside.split_once(':') {
                if !id.is_empty()
                    && id.len() <= 40
                    && id.bytes().all(|b| b.is_ascii_digit())
                    && !name.is_empty()
                    && name.chars().count() <= 80
                {
                    result.push(Part::emote(name, format!("kick:{id}")));
                    rest = &token[end + 1..];
                    continue;
                }
            }
        }
        result.push(Part::text("[emote:"));
        rest = &token[7..];
    }
    if !rest.is_empty() || result.is_empty() {
        result.push(Part::text(rest));
    }
    result
}

// unit: chat message parsing offsets and markup.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn twitch_channel_emotes_keep_tagged_names_and_ranges() {
        for id in [
            "emotesv2_c007a16f36d24120ba681fa8a0b64978".to_owned(),
            "channel-emote_1".to_owned(),
            "a".repeat(80),
        ] {
            let parts = twitch("ohzechSORRY hi", &format!("{id}:0-10"));
            assert_eq!(parts[0].kind, "emote", "{id}");
            assert_eq!(parts[0].key, Some(format!("twitch:{id}")));
            assert_eq!(parts[0].text, "ohzechSORRY");
            assert_eq!(
                parts.iter().map(|p| p.text.as_str()).collect::<String>(),
                "ohzechSORRY hi"
            );
        }
    }
    #[test]
    fn twitch_invalid_ids_leave_literal_text() {
        // Slash separates IRC emote groups; path-component rejection is also
        // exercised directly at the native asset boundary.
        for id in ["", "a.b", "a:b", "a b", "é", &"a".repeat(81)] {
            assert_eq!(
                twitch("ohzechSORRY hi", &format!("{id}:0-10")),
                vec![Part::text("ohzechSORRY hi")]
            );
        }
    }
    #[test]
    fn twitch_offsets_are_unicode_scalars_and_bad_ranges_keep_text() {
        let parts = twitch("🙂 Kappa Kappa", "25:2-6,8-12/25:99-100/no:0-x");
        assert_eq!(parts.iter().filter(|p| p.kind == "emote").count(), 2);
        assert_eq!(
            parts.iter().map(|p| p.text.as_str()).collect::<String>(),
            "🙂 Kappa Kappa"
        );
        assert_eq!(twitch("hello", "25:0-99")[0].text, "hello");
        let around = twitch("Kappa hi Kappa", "25:0-4,9-13/25:0-4/25:1-3/25:x-y");
        assert_eq!(
            around.iter().filter(|p| p.kind == "emote").count(),
            2,
            "duplicate and overlapping ranges are ignored"
        );
        assert_eq!(
            around.iter().map(|p| p.text.as_str()).collect::<String>(),
            "Kappa hi Kappa"
        );
    }
    #[test]
    fn twitch_gifs_cover_their_caption_and_keep_the_full_url() {
        let caption = "[Y A Y Yes GIF by Djemilah Birnie]";
        let url = "https://media4.giphy.com/media/v1.Y2lk/joSNxeswxuc74Juo8X/giphy.gif?cid=a,b&rid=giphy.gif&ct=g";
        let parts = twitch_message(caption, "", &format!("0-33|joSNxeswxuc74Juo8X|{url}"));
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, "gif");
        assert_eq!(parts[0].text, caption);
        assert_eq!(
            parts[0].key,
            Some(format!("gif:{url}")),
            "the URL is never modified"
        );

        let two = twitch_message(
            "🙂 [A GIF] Kappa [B GIF]",
            "25:10-14",
            "2-8|a|https://media.giphy.com/media/a/giphy.gif?x=1,2,16-22|b|https://i.giphy.com/b.gif",
        );
        assert_eq!(
            two.iter().map(|p| p.kind).collect::<Vec<_>>(),
            ["text", "gif", "text", "emote", "text", "gif"]
        );
        assert_eq!(
            two[1].key.as_deref(),
            Some("gif:https://media.giphy.com/media/a/giphy.gif?x=1,2")
        );
        assert_eq!(
            two.iter().map(|p| p.text.as_str()).collect::<String>(),
            "🙂 [A GIF] Kappa [B GIF]"
        );
    }
    #[test]
    fn malformed_twitch_gifs_leave_the_caption_as_text() {
        for tag in [
            "",
            "0-99|a|https://media.giphy.com/a.gif",
            "x-3|a|u",
            "0-3|a",
            "0-3|a|",
            "3-0|a|u",
        ] {
            assert_eq!(
                twitch_message("[GIF]", "", tag),
                vec![Part::text("[GIF]")],
                "{tag}"
            );
        }
    }
    #[test]
    fn kick_tokens_do_not_leak_markup_or_eat_invalid_text() {
        let parts = kick("hi [emote:123:Wave] [emote:no:bad]");
        assert_eq!(parts[1].key.as_deref(), Some("kick:123"));
        assert_eq!(
            parts.iter().map(|p| p.text.as_str()).collect::<String>(),
            "hi Wave [emote:no:bad]"
        );
    }
}
