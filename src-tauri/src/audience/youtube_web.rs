//! Unofficial, keyless read of YouTube's public Live chat page. Schema changes are visible
//! errors; no browser cookies, account credentials or stream keys enter this reader.
use super::{clean, parts::Part, status, ChatEvent, Connect, Feed, ReaderFailure, MAX_BODY};
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::Mutex;

const CHANGED: ReaderFailure =
    ReaderFailure::Terminal("YouTube changed its chat page; use an API key.");
const PAGE_LIMIT: usize = 8 * 1024 * 1024;

fn channel_live_url(channel: &str) -> Result<reqwest::Url, ReaderFailure> {
    let mut url = reqwest::Url::parse("https://www.youtube.com/").map_err(|_| CHANGED)?;
    let mut path = url.path_segments_mut().map_err(|_| CHANGED)?;
    if channel.starts_with("UC") && channel.len() == 24 {
        path.push("channel").push(channel);
    } else {
        path.push(&format!("@{}", channel.trim_start_matches('@')));
    }
    path.push("live");
    drop(path);
    Ok(url)
}

fn object_after(page: &str, marker: &str) -> Option<Value> {
    let start = page.find(marker)? + marker.len();
    let bytes = page.as_bytes();
    let from = start + page[start..].find('{')?;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for (offset, &byte) in bytes[from..].iter().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if byte == b'{' {
            depth += 1;
        } else if byte == b'}' {
            depth -= 1;
            if depth == 0 {
                return serde_json::from_str(&page[from..from + offset + 1]).ok();
            }
        }
    }
    None
}
fn quoted_after(page: &str, marker: &str) -> Option<String> {
    let rest = &page[page.find(marker)? + marker.len()..];
    let from = rest.find(':')? + 1 + rest[rest.find(':')? + 1..].find('"')?;
    let tail = &rest[from..];
    serde_json::from_str::<String>(&tail[..tail[1..].find('"')? + 2]).ok()
}
fn visit<'a>(value: &'a Value, key: &str, found: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            for (name, child) in map {
                if name == key {
                    found.push(child);
                }
                visit(child, key, found);
            }
        }
        Value::Array(items) => {
            for child in items {
                visit(child, key, found);
            }
        }
        _ => {}
    }
}
fn live_chat_continuation(page: &str) -> Option<(String, String)> {
    let version = quoted_after(page, "INNERTUBE_CLIENT_VERSION")?;
    let data = object_after(page, "ytInitialData")?;
    let mut items = Vec::new();
    visit(&data, "subMenuItems", &mut items);
    for list in items {
        for item in list.as_array().into_iter().flatten() {
            let title = item["title"]
                .as_str()
                .or_else(|| item["title"]["simpleText"].as_str())
                .unwrap_or("");
            if title.eq_ignore_ascii_case("Live chat") {
                let mut values = Vec::new();
                visit(item, "reloadContinuationData", &mut values);
                if let Some(value) = values.first().and_then(|v| v["continuation"].as_str()) {
                    return Some((version, value.into()));
                }
            }
        }
    }
    None
}
fn video_from_handle_page(page: &str) -> Option<String> {
    if !page.contains("\"isLive\":true") {
        return None;
    }
    let at = page.find("watch?v=")? + "watch?v=".len();
    let id: String = page[at..].chars().take(11).collect();
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then_some(id)
}
fn video_from_location(location: &str) -> Option<String> {
    let base = reqwest::Url::parse("https://www.youtube.com/").ok()?;
    let url = base.join(location).ok()?;
    if url.host_str() != Some("www.youtube.com") || url.path() != "/watch" {
        return None;
    }
    url.query_pairs()
        .find(|(key, _)| key == "v")
        .map(|(_, value)| value.into_owned())
        .filter(|id| {
            id.len() == 11
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}
fn next(page: &Value) -> Option<(String, u64)> {
    for key in [
        "invalidationContinuationData",
        "timedContinuationData",
        "liveChatReplayContinuationData",
    ] {
        let mut values = Vec::new();
        visit(page, key, &mut values);
        if let Some(item) = values.first() {
            if let Some(token) = item["continuation"].as_str() {
                let wait = item["timeoutMs"].as_u64().unwrap_or(5000).max(2000);
                return Some((token.into(), wait));
            }
        }
    }
    None
}
fn runs(value: &Value) -> (String, Vec<Part>) {
    let mut text = String::new();
    let mut parts = Vec::new();
    for run in value["runs"].as_array().into_iter().flatten() {
        if let Some(raw) = run["text"].as_str() {
            let raw = clean(raw, 2000);
            text.push_str(&raw);
            parts.push(Part::text(raw));
        } else if let Some(emoji) = run["emoji"].as_object() {
            let name = emoji
                .get("shortcuts")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = if name.is_empty() {
                emoji.get("emojiId").and_then(Value::as_str).unwrap_or("")
            } else {
                name
            };
            let name = clean(name, 80);
            text.push_str(&name);
            parts.push(Part::emote(
                &name,
                format!(
                    "youtube:{}",
                    clean(
                        emoji.get("emojiId").and_then(Value::as_str).unwrap_or(""),
                        80
                    )
                ),
            ));
        }
    }
    (text, parts)
}
fn apply(
    feed: &mut Feed,
    page: &Value,
    unknown_only_pages: &mut u8,
) -> Result<(String, u64), ReaderFailure> {
    let mut actions = Vec::new();
    visit(page, "addChatItemAction", &mut actions);
    let has_actions = !actions.is_empty();
    let mut known = 0usize;
    for action in actions {
        let item = &action["item"];
        if item["liveChatSponsorshipsGiftRedemptionAnnouncementRenderer"].is_object()
            || item["liveChatPlaceholderItemRenderer"].is_object()
            || item["liveChatViewerEngagementMessageRenderer"].is_object()
            || item["liveChatBannerRenderer"].is_object()
        {
            known += 1;
            continue;
        }
        let types = [
            ("liveChatTextMessageRenderer", "msg", ""),
            ("liveChatPaidMessageRenderer", "superchat", "superchat"),
            ("liveChatPaidStickerRenderer", "sticker", "sticker"),
            ("liveChatMembershipItemRenderer", "member", "membership"),
            (
                "liveChatSponsorshipsGiftPurchaseAnnouncementRenderer",
                "giftmember",
                "giftmember",
            ),
        ];
        let mut mapped = false;
        for (renderer, kind, code) in types {
            let value = &item[renderer];
            if !value.is_object() {
                continue;
            }
            mapped = true;
            known += 1;
            let Some(id) = value["id"].as_str() else {
                continue;
            };
            let author = value["authorName"]["simpleText"]
                .as_str()
                .or_else(|| {
                    value["header"]["liveChatSponsorshipsHeaderRenderer"]["authorName"]
                        ["simpleText"]
                        .as_str()
                })
                .unwrap_or("");
            let author_id = value["authorExternalChannelId"].as_str().unwrap_or("");
            for run in value["message"]["runs"].as_array().into_iter().flatten() {
                if run["emoji"]["isCustomEmoji"] != true {
                    continue;
                }
                if let (Some(id), Some(url)) = (
                    run["emoji"]["emojiId"].as_str(),
                    run["emoji"]["image"]["thumbnails"]
                        .as_array()
                        .and_then(|items| items.first())
                        .and_then(|item| item["url"].as_str()),
                ) {
                    feed.emotes.register_custom("youtube", id, url);
                }
            }
            let message = if value["message"]["runs"].is_array() {
                &value["message"]
            } else if value["headerSubtext"]["runs"].is_array() {
                &value["headerSubtext"]
            } else {
                &value["header"]["liveChatSponsorshipsHeaderRenderer"]["headerSubtext"]
            };
            let (text, parts) = runs(message);
            feed.push("youtube", id, author_id, author, &text);
            feed.decorate("youtube", id, |entry| {
                entry.kind = kind;
                if !code.is_empty() {
                    let amount = value["purchaseAmountText"]["simpleText"]
                        .as_str()
                        .unwrap_or("");
                    let mut event = ChatEvent::new(kind, code);
                    if !amount.is_empty() {
                        event.amount = Some(clean(amount, 40));
                    }
                    entry.event = Some(event);
                }
            });
            feed.rich_parts("youtube", id, parts);
        }
        if !mapped {
            feed.unknown_event(1);
        }
    }
    // Removals run after this page's additions, so a message added and deleted together stays gone.
    for key in ["removeChatItemAction", "markChatItemAsDeletedAction"] {
        let mut removals = Vec::new();
        visit(page, key, &mut removals);
        for removal in removals {
            feed.remove("youtube", removal["targetItemId"].as_str().unwrap_or(""));
        }
    }
    for key in [
        "removeChatItemByAuthorAction",
        "markChatItemsByAuthorAsDeletedAction",
    ] {
        let mut removals = Vec::new();
        visit(page, key, &mut removals);
        for removal in removals {
            feed.remove_author(
                "youtube",
                removal["externalChannelId"].as_str().unwrap_or(""),
            );
        }
    }
    if known == 0 && has_actions {
        *unknown_only_pages = unknown_only_pages.saturating_add(1);
    } else {
        *unknown_only_pages = 0;
    }
    if *unknown_only_pages >= 3 {
        return Err(CHANGED);
    }
    next(page).ok_or_else(|| {
        if page.to_string().contains("chatEnded") {
            ReaderFailure::Ended
        } else {
            CHANGED
        }
    })
}
async fn body(mut response: reqwest::Response, limit: usize) -> Result<String, ReaderFailure> {
    if !response.status().is_success() {
        return Err(ReaderFailure::Transient(
            "YouTube public chat is unavailable.",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ReaderFailure::Transient("YouTube public chat is unavailable."))?
    {
        if bytes.len() + chunk.len() > limit {
            return Err(CHANGED);
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| CHANGED)
}
pub(super) async fn run(feed: &Mutex<Feed>, input: &Connect) -> Result<(), ReaderFailure> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::COOKIE,
        reqwest::header::HeaderValue::from_static("CONSENT=YES+1; SOCS=CAI"),
    );
    let http = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36")
        .default_headers(headers)
        .build()
        .map_err(|_| CHANGED)?;
    let video = if !input.video.is_empty() {
        input.video.clone()
    } else {
        loop {
            let url = channel_live_url(&input.channel)?;
            let response = http
                .get(url)
                .send()
                .await
                .map_err(|_| ReaderFailure::Transient("YouTube public chat is unavailable."))?;
            let video = if response.status().is_redirection() {
                response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(video_from_location)
            } else {
                video_from_handle_page(&body(response, PAGE_LIMIT).await?)
            };
            if let Some(video) = video {
                break video;
            }
            status(
                feed,
                1,
                "waiting",
                "Waiting for a live stream on this channel",
            )
            .await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    };
    let page = body(
        http.get("https://www.youtube.com/live_chat")
            .query(&[("is_popout", "1"), ("v", &video)])
            .send()
            .await
            .map_err(|_| CHANGED)?,
        PAGE_LIMIT,
    )
    .await?;
    let (version, mut continuation) = live_chat_continuation(&page).ok_or(CHANGED)?;
    let mut unknown_only_pages = 0;
    loop {
        status(
            feed,
            1,
            "connected",
            "Reading public live chat · No key · may stop working",
        )
        .await;
        let response = http.post("https://www.youtube.com/youtubei/v1/live_chat/get_live_chat")
            .json(&json!({"context":{"client":{"clientName":"WEB","clientVersion":version,"hl":"en"}},"continuation":continuation}))
            .send().await.map_err(|_| ReaderFailure::Transient("YouTube public chat is unavailable."))?;
        let page: Value =
            serde_json::from_str(&body(response, MAX_BODY).await?).map_err(|_| CHANGED)?;
        let (token, delay) = apply(&mut *feed.lock().await, &page, &mut unknown_only_pages)?;
        continuation = token;
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

// unit: YouTube live pages faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_ids_and_handles_request_their_own_live_page() {
        assert_eq!(
            channel_live_url("UCabcdefghijklmnopqrstuv").unwrap().path(),
            "/channel/UCabcdefghijklmnopqrstuv/live"
        );
        assert_eq!(
            channel_live_url("elevenchars").unwrap().path(),
            "/@elevenchars/live"
        );
        assert_eq!(
            channel_live_url("@UCabcdefghijklmnopqrstuv")
                .unwrap()
                .path(),
            "/@UCabcdefghijklmnopqrstuv/live"
        );
    }
    #[test]
    fn chooses_live_chat_over_top_chat_and_maps_a_message() {
        let html = r#"INNERTUBE_CLIENT_VERSION":"2.1"; var ytInitialData = {"subMenuItems":[{"title":"Top chat","reloadContinuationData":{"continuation":"top"}},{"title":"Live chat","reloadContinuationData":{"continuation":"live"}}]};"#;
        assert_eq!(
            live_chat_continuation(html),
            Some(("2.1".into(), "live".into()))
        );
        let feed = super::super::Service::new();
        let page = json!({"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"id":"a","authorName":{"simpleText":"Viewer"},"authorExternalChannelId":"user","message":{"runs":[{"text":"Hi "},{"emoji":{"emojiId":"e1","shortcuts":[":wave:"]}}]}}}},"invalidationContinuationData":{"continuation":"next","timeoutMs":1000}});
        let mut guard = feed.feed.try_lock().unwrap();
        assert_eq!(
            apply(&mut guard, &page, &mut 0).unwrap(),
            ("next".into(), 2000)
        );
        assert_eq!(guard.snapshot.messages[0].text, "Hi :wave:");
    }
    #[test]
    fn moderator_removals_take_messages_off_the_feed() {
        let feed = super::super::Service::new();
        let message = |id: &str, author: &str| json!({"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"id":id,"authorName":{"simpleText":author},"authorExternalChannelId":author,"message":{"runs":[{"text":"hi"}]}}}}});
        let page = json!({"actions":[message("a","one"),message("b","two"),message("c","three"),message("d","three"),message("e","four"),
            {"removeChatItemAction":{"targetItemId":"a"}},
            {"markChatItemAsDeletedAction":{"deletedStateMessage":{"runs":[{"text":"[message deleted]"}]},"targetItemId":"b"}},
            {"removeChatItemByAuthorAction":{"externalChannelId":"three"}}],
            "invalidationContinuationData":{"continuation":"next","timeoutMs":1000}});
        let mut guard = feed.feed.try_lock().unwrap();
        apply(&mut guard, &page, &mut 0).unwrap();
        let ids: Vec<_> = guard
            .snapshot
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["e"]);
        let page = json!({"actions":[{"markChatItemsByAuthorAsDeletedAction":{"deletedStateMessage":{"runs":[]},"externalChannelId":"four"}}],
            "invalidationContinuationData":{"continuation":"next","timeoutMs":1000}});
        apply(&mut guard, &page, &mut 0).unwrap();
        assert!(guard.snapshot.messages.is_empty());
    }
    #[tokio::test]
    async fn completed_public_chat_is_not_a_reader_error() {
        let service = super::super::Service::new();
        let mut feed = service.feed.try_lock().unwrap();
        let failure = apply(&mut feed, &json!({"chatEnded":true}), &mut 0).unwrap_err();
        drop(feed);
        // Exercise the same supervisor used by the public reader, not just its text.
        super::super::run_reader(&service.feed, 1, || async { Err(failure) })
            .await
            .unwrap();
        assert_eq!(
            service.feed.try_lock().unwrap().snapshot.providers[1].state,
            "ended"
        );
    }

    #[test]
    fn handle_resolution_and_changed_page_have_clear_outcomes() {
        assert_eq!(
            video_from_location("/watch?v=abcdefghijk"),
            Some("abcdefghijk".into())
        );
        assert_eq!(
            video_from_location("https://evil.invalid/watch?v=abcdefghijk"),
            None
        );
        assert_eq!(
            video_from_handle_page(
                r#"<link href="/watch?v=abcdefghijk"><script>"isLive":true</script>"#
            ),
            Some("abcdefghijk".into())
        );
        assert_eq!(
            video_from_handle_page(
                r#"<link href="/watch?v=abcdefghijk"><script>"isLive":false</script>"#
            ),
            None
        );
        assert_eq!(live_chat_continuation("YouTube consent page"), None);
        let service = super::super::Service::new();
        let mut feed = service.feed.try_lock().unwrap();
        let page = json!({"actions":[
            {"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"id":"a","authorName":{"simpleText":"Viewer"},"message":{"runs":[{"text":"Hi"}]}}}}},
            {"addChatItemAction":{"item":{"changedRenderer":{"id":"x"}}}}
        ],"invalidationContinuationData":{"continuation":"next"}});
        let mut unknown_only_pages = 0;
        assert_eq!(
            apply(&mut feed, &page, &mut unknown_only_pages).unwrap().0,
            "next"
        );
        assert_eq!(feed.snapshot.messages.back().unwrap().text, "Hi");
        assert_eq!(feed.unknown_events[1], 1);
        assert_eq!(unknown_only_pages, 0);
        let unknown_page = json!({"addChatItemAction":{"item":{"changedRenderer":{"id":"y"}}},"invalidationContinuationData":{"continuation":"following"}});
        assert_eq!(
            apply(&mut feed, &unknown_page, &mut unknown_only_pages)
                .unwrap()
                .0,
            "following"
        );
        assert!(apply(&mut feed, &unknown_page, &mut unknown_only_pages).is_ok());
        assert!(matches!(
            apply(&mut feed, &unknown_page, &mut unknown_only_pages),
            Err(ReaderFailure::Terminal(_))
        ));
    }
    #[test]
    fn gift_and_membership_announcements_use_header_fields_when_message_is_absent() {
        let service = super::super::Service::new();
        let mut feed = service.feed.try_lock().unwrap();
        let page = json!({"actions":[
            {"addChatItemAction":{"item":{"liveChatSponsorshipsGiftPurchaseAnnouncementRenderer":{"id":"gift","header":{"liveChatSponsorshipsHeaderRenderer":{"authorName":{"simpleText":"Gifter"},"headerSubtext":{"runs":[{"text":"gave five memberships"}]}}}}}}},
            {"addChatItemAction":{"item":{"liveChatMembershipItemRenderer":{"id":"member","authorName":{"simpleText":"Member"},"headerSubtext":{"runs":[{"text":"Member for twelve months"}]}}}}}
        ],"timedContinuationData":{"continuation":"next"}});
        apply(&mut feed, &page, &mut 0).unwrap();
        assert_eq!(feed.snapshot.messages[0].author, "Gifter");
        assert_eq!(feed.snapshot.messages[0].text, "gave five memberships");
        assert_eq!(feed.snapshot.messages[1].text, "Member for twelve months");
    }
}
