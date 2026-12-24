//! Accept ordinary share links, then pass only identifiers to fixed provider endpoints.
use super::Connect;

fn link(text: &str) -> Result<Option<reqwest::Url>, String> {
    if !text.contains('/') && !text.contains(':') {
        return Ok(None);
    }
    let parsed = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let url =
        reqwest::Url::parse(&parsed).map_err(|_| "Enter a valid channel or live-video link.")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err("Use a normal public channel or live-video link.".into());
    }
    Ok(Some(url))
}
fn segments(url: &reqwest::Url) -> Vec<String> {
    url.path_segments()
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .map(|part| {
            // Reuse the URL library's percent decoder, preserving literal '+' and '&' in paths.
            let mut decoder = url.clone();
            decoder.set_query(Some(&format!(
                "v={}",
                part.replace('+', "%2B").replace('&', "%26")
            )));
            decoder
                .query_pairs()
                .next()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        })
        .collect()
}
fn youtube_video(url: &reqwest::Url) -> Option<String> {
    let path = segments(url);
    match url.host_str()? {
        "youtu.be" | "www.youtu.be" => (path.len() == 1).then(|| path[0].clone()),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" => match path.as_slice() {
            [kind] if kind == "watch" => url
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, v)| v.into_owned()),
            [kind, id] if matches!(kind.as_str(), "live" | "shorts" | "embed") => Some(id.clone()),
            _ => None,
        },
        _ => None,
    }
}
pub(super) fn normalize(input: &mut Connect) -> Result<(), String> {
    input.channel = input.channel.trim().to_owned();
    input.video = input.video.trim().to_owned();
    input.api_key = input.api_key.trim().to_owned();
    if input.source == "youtube" && input.mode == "no_key" {
        input.api_key = String::new();
    }
    if !matches!(input.source.as_str(), "youtube" | "tiktok") {
        input.api_key.clear();
    }
    if input.channel.len() > 2048
        || input.video.len() > 2048
        || input
            .channel
            .chars()
            .chain(input.video.chars())
            .any(char::is_control)
    {
        return Err("Enter a channel name or a valid public link.".into());
    }
    if input.source == "youtube" {
        if let Some(url) = link(&input.video)? {
            input.video = youtube_video(&url).ok_or("Use a YouTube watch, live or share link.")?;
        }
        if let Some(url) = link(&input.channel)? {
            if let Some(video) = youtube_video(&url) {
                if !input.video.is_empty() && input.video != video {
                    return Err(
                        "The two YouTube links name different videos. Choose one live video."
                            .into(),
                    );
                }
                input.video = video;
                input.channel.clear();
            } else {
                if !matches!(
                    url.host_str(),
                    Some("youtube.com" | "www.youtube.com" | "m.youtube.com")
                ) {
                    return Err("Use a YouTube channel or live-video link.".into());
                }
                input.channel = match segments(&url).as_slice() {
                    [handle] if handle.starts_with('@') => handle.clone(),
                    [kind, id] if kind == "channel" && id.starts_with("UC") && id.len() == 24 => {
                        id.clone()
                    }
                    _ => {
                        return Err("Use a YouTube @handle, channel link or live-video link.".into())
                    }
                };
            }
        }
    } else {
        // Non-YouTube connections must never inherit a hidden video field.
        input.video.clear();
        if let Some(url) = link(&input.channel)? {
            let allowed = match input.source.as_str() {
                "twitch" => matches!(
                    url.host_str(),
                    Some("twitch.tv" | "www.twitch.tv" | "m.twitch.tv")
                ),
                "kick" => matches!(url.host_str(), Some("kick.com" | "www.kick.com")),
                "tiktok" => matches!(
                    url.host_str(),
                    Some("tiktok.com" | "www.tiktok.com" | "m.tiktok.com")
                ),
                _ => false,
            };
            if !allowed {
                return Err("The link does not match the selected platform. Use its full channel/profile link.".into());
            }
            input.channel = match segments(&url).as_slice() {
                [channel] => channel.clone(),
                [channel, tail]
                    if (input.source == "tiktok" && tail == "live")
                        || (input.source == "kick" && tail == "chatroom") =>
                {
                    channel.clone()
                }
                [prefix, channel, tail]
                    if input.source == "twitch" && prefix == "popout" && tail == "chat" =>
                {
                    channel.clone()
                }
                _ => {
                    return Err(
                        "Use the channel/profile link, rather than a clip or individual post."
                            .into(),
                    )
                }
            };
        }
    }
    let explicit_handle = input.channel.starts_with('@');
    let channel = input.channel.trim_start_matches('@');
    input.channel = if input.source == "youtube"
        && input.mode == "no_key"
        && !channel.is_empty()
        && (explicit_handle || !(channel.starts_with("UC") && channel.len() == 24))
    {
        format!("@{channel}")
    } else {
        channel.to_owned()
    };
    Ok(())
}

// unit: hostile channel links; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    fn input(source: &str, channel: &str, video: &str) -> Connect {
        Connect {
            source: source.into(),
            channel: channel.into(),
            video: video.into(),
            api_key: String::new(),
            mode: String::new(),
        }
    }
    #[test]
    fn public_channel_links_become_identifiers_without_tracking_parameters() {
        for (source, link, expected) in [
            (
                "twitch",
                "https://www.twitch.tv/streamer?tracking=private",
                "streamer",
            ),
            ("twitch", "twitch.tv/popout/streamer/chat", "streamer"),
            ("kick", "https://kick.com/channel/chatroom", "channel"),
            (
                "tiktok",
                "https://www.tiktok.com/@creator/live?share=private",
                "creator",
            ),
            ("youtube", "https://youtube.com/@%E6%97%A5%E6%9C%AC", "日本"),
        ] {
            let mut value = input(source, link, "");
            normalize(&mut value).unwrap();
            assert_eq!(value.channel, expected);
            assert!(value.video.is_empty());
        }
    }
    #[test]
    fn youtube_share_watch_and_live_links_work_in_either_field() {
        for url in [
            "https://youtu.be/abcdefghijk?si=tracking",
            "https://www.youtube.com/watch?v=abcdefghijk&feature=share",
            "youtube.com/live/abcdefghijk",
        ] {
            let mut value = input("youtube", url, "");
            normalize(&mut value).unwrap();
            assert_eq!(value.video, "abcdefghijk");
            assert!(value.channel.is_empty());
            let mut value = input("youtube", "@creator", url);
            normalize(&mut value).unwrap();
            assert_eq!(value.video, "abcdefghijk");
            assert_eq!(value.channel, "creator");
        }
    }
    #[test]
    fn hostile_mismatched_and_ambiguous_links_are_rejected() {
        for value in [
            input("twitch", "https://twitch.tv.evil.invalid/name", ""),
            input("kick", "https://user:secret@kick.com/name", ""),
            input("kick", "https://kick.com:1234/name", ""),
            input("tiktok", "https://vm.tiktok.com/shortcode/", ""),
            input("youtube", "https://evil.invalid/@name", ""),
            input("youtube", "@name", "file:///private"),
            input("youtube", "https://youtu.be/abcdefghijk", "zyxwvutsrqp"),
        ] {
            let mut value = value;
            assert!(normalize(&mut value).is_err());
        }
    }
}
