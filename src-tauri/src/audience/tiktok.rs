//! Euler's managed TikTok JSON WebSocket. No SDK or account cookies.
//! Wire contract: Euler-WebSocket-SDK bundled events, explicitly selected v2 schema.
use super::{Connect, Feed, MAX_BODY};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

const SLOT: usize = 2;
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
pub(super) const KEY_REJECTED: &str =
    "Euler Stream rejected the API key. Check it and connect again.";

pub(super) fn validate(input: &Connect) -> Result<(), String> {
    if input.channel.is_empty()
        || input.channel.len() > 24
        || input.channel.ends_with('.')
        || !input
            .channel
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
    {
        return Err("Enter a TikTok username, without a link (for example @yourname).".into());
    }
    if input.api_key.is_empty()
        || input.api_key.len() > 256
        || !input.api_key.bytes().all(|c| c.is_ascii_graphic())
    {
        return Err(
            "Enter your Euler Stream API key. Mora saves it in Windows Credential Manager.".into(),
        );
    }
    Ok(())
}

fn connection_url(input: &Connect) -> Result<reqwest::Url, Failure> {
    let mut url =
        reqwest::Url::parse("wss://ws.eulerstream.com/").map_err(|_| Failure::protocol())?;
    url.query_pairs_mut()
        .append_pair("uniqueId", &input.channel.to_ascii_lowercase())
        .append_pair("apiKey", &input.api_key)
        .append_pair("features.schemaVersion", "v2")
        .append_pair("features.bundleEvents", "true")
        .append_pair("features.rawMessages", "false")
        .append_pair("features.includeRawBytes", "false");
    Ok(url)
}

// All messages are local constants. Never forward a URL, remote error, close reason or key.
#[derive(Debug)]
struct Failure {
    state: &'static str,
    message: &'static str,
    retry: bool,
}
impl Failure {
    fn connection() -> Self {
        Self {
            state: "error",
            message: "TikTok connection interrupted. Check your connection and connect again.",
            retry: true,
        }
    }
    fn protocol() -> Self {
        Self {
            state: "error",
            message: "TikTok returned an unsupported response. Connect again later.",
            retry: false,
        }
    }
    fn code(code: u16) -> Self {
        let (state, message, retry) = match code {
            1000 => ("ended", "TikTok connection closed. Connect again to resume.", false),
            4005 => ("ended", "This TikTok LIVE has ended.", false),
            4404 => ("offline", "This TikTok channel is offline. Connect again when it is live.", false),
            401 | 4401 => ("error", KEY_REJECTED, false),
            403 | 4403 => ("error", "Euler Stream denied access. Check your account's WebSocket access.", false),
            429 | 4429 => ("error", "Euler Stream connection limit reached. Close unused connections or wait before reconnecting.", false),
            4400 => ("error", "Euler Stream rejected the connection settings. Check the username and connect again.", false),
            1011 | 4006 | 4500 | 4555 | 4556 | 4557 | 500..=599 => return Self::connection(),
            _ => ("error", "TikTok connection closed unexpectedly. Connect again.", false),
        };
        Self {
            state,
            message,
            retry,
        }
    }
}

/// Returns `Err(KEY_REJECTED)` only when Euler rejects a key it never accepted in this run.
pub(super) async fn run(
    feed: &Mutex<Feed>,
    input: &Connect,
    broadcasting: &AtomicBool,
) -> Result<(), &'static str> {
    run_with(feed, broadcasting, || connect(feed, input)).await
}

async fn run_with<F, Fut>(
    feed: &Mutex<Feed>,
    broadcasting: &AtomicBool,
    mut connection: F,
) -> Result<(), &'static str>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), Failure>>,
{
    let (mut failures, mut waits, mut accepted) = (0, 0, false);
    loop {
        let started = Instant::now();
        {
            let mut feed = feed.lock().await;
            feed.snapshot.providers[SLOT].retry_at = None;
            if feed.summary.active {
                feed.summary.summary.tiktok_attempts += 1;
            }
        }
        let failure = match connection().await {
            Ok(()) => return Ok(()),
            Err(failure) => failure,
        };
        if feed.lock().await.snapshot.providers[SLOT].state == "connected" {
            accepted = true;
            waits = 0;
        }
        // The normalized failure is safe to retain. Raw upstream text and the room
        // identifier are excluded from both the log and the stream summary.
        tracing::info!(
            state = failure.state,
            reason = failure.message,
            "TikTok chat connection ended"
        );
        {
            let mut feed = feed.lock().await;
            feed.tiktok_last_issue = Some(failure.message);
            if feed.summary.active {
                feed.summary.summary.tiktok_last_issue = Some(failure.message.to_owned());
            }
        }
        // Euler checks the key before it reports the room, so offline also proves the key.
        if matches!(failure.state, "offline" | "ended") {
            accepted = true;
            super::status(feed, SLOT, "waiting", "Waiting for TikTok LIVE").await;
            wait_for_live(feed, broadcasting, &mut waits).await;
            failures = 0;
            continue;
        }
        if started.elapsed() >= super::SETTLED {
            failures = 0;
        }
        if !failure.retry {
            if failure.message == KEY_REJECTED && !accepted {
                return Err(KEY_REJECTED);
            }
            super::status(feed, SLOT, failure.state, failure.message).await;
            if !accepted {
                return Ok(());
            }
            // The reason stays up while a chat that worked waits for its next try.
            let deadline = Instant::now() + super::SLOW_RETRY;
            feed.lock().await.snapshot.providers[SLOT].retry_at = Some(deadline);
            tokio::time::sleep_until(deadline).await;
            if !broadcasting.load(Ordering::Relaxed) {
                super::status(feed, SLOT, "waiting", "Waiting for TikTok LIVE").await;
                wait_for_live(feed, broadcasting, &mut waits).await;
            }
            continue;
        }
        super::status(
            feed,
            SLOT,
            "connecting",
            "TikTok connection interrupted · reconnecting…",
        )
        .await;
        let deadline = Instant::now() + super::retry_wait(failures);
        feed.lock().await.snapshot.providers[SLOT].retry_at = Some(deadline);
        tokio::time::sleep_until(deadline).await;
        failures += 1;
    }
}

/// Mora left open while not streaming opens no Euler connections. While Mora broadcasts, an
/// offline room is rechecked after 30 s, 1, 2 and 4 min, then every 5 min; each new broadcast
/// restarts that schedule.
async fn wait_for_live(feed: &Mutex<Feed>, broadcasting: &AtomicBool, waits: &mut u32) {
    let mut deadline = broadcasting
        .load(Ordering::Relaxed)
        .then(|| Instant::now() + offline_wait(*waits));
    feed.lock().await.snapshot.providers[SLOT].retry_at = deadline;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match (deadline, broadcasting.load(Ordering::Relaxed)) {
            (None, true) => {
                *waits = 0;
                deadline = Some(Instant::now() + offline_wait(*waits));
            }
            (Some(_), false) => deadline = None,
            (Some(when), true) if Instant::now() >= when => {
                *waits += 1;
                return;
            }
            _ => continue,
        }
        feed.lock().await.snapshot.providers[SLOT].retry_at = deadline;
    }
}

fn offline_wait(waits: u32) -> Duration {
    Duration::from_secs((30 << waits.min(4)).min(300))
}

async fn connect(feed: &Mutex<Feed>, input: &Connect) -> Result<(), Failure> {
    let url = connection_url(input)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_BODY))
        .max_frame_size(Some(MAX_BODY));
    let (socket, _) = timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_with_config(url.as_str(), Some(config), false),
    )
    .await
    .map_err(|_| Failure::connection())?
    .map_err(|error| match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            Failure::code(response.status().as_u16())
        }
        _ => Failure::connection(),
    })?;
    session(socket, feed).await
}

async fn session<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut socket: tokio_tungstenite::WebSocketStream<S>,
    feed: &Mutex<Feed>,
) -> Result<(), Failure> {
    let mut joined = false;
    let mut join_deadline = Instant::now() + JOIN_TIMEOUT;
    let mut last_frame = Instant::now();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(25));
    loop {
        let deadline = if joined {
            last_frame + IDLE_TIMEOUT
        } else {
            join_deadline
        };
        let frame = tokio::select! {
            result = timeout_at(deadline, socket.next()) => result.map_err(|_| Failure::connection())?
                .ok_or_else(Failure::connection)?.map_err(|_| Failure::connection())?,
            _ = heartbeat.tick() => {
                timeout(Duration::from_secs(10), socket.send(Message::Ping(Vec::new().into())))
                    .await.map_err(|_| Failure::connection())?.map_err(|_| Failure::connection())?;
                continue;
            }
        };
        last_frame = Instant::now();
        match frame {
            Message::Text(text) => {
                let mut locked = feed.lock().await;
                if let Err(failure) = apply(&mut locked, text.as_str()) {
                    drop(locked);
                    let _ = timeout(Duration::from_secs(2), socket.close(None)).await;
                    return Err(failure);
                }
                let ready = locked.snapshot.providers[SLOT].state == "connected";
                if joined && !ready {
                    join_deadline = Instant::now() + JOIN_TIMEOUT;
                }
                joined = ready;
            }
            Message::Ping(_) => {
                // Tungstenite queued the matching Pong while reading this frame.
                timeout(Duration::from_secs(10), socket.flush())
                    .await
                    .map_err(|_| Failure::connection())?
                    .map_err(|_| Failure::connection())?;
            }
            Message::Close(frame) => {
                return Err(frame.map_or_else(Failure::connection, |f| Failure::code(f.code.into())))
            }
            Message::Binary(_) => return Err(Failure::protocol()),
            _ => {}
        }
    }
}

fn id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|v| !v.is_empty() && *v != "0" && v.len() <= 256)
        .map(str::to_owned)
        .or_else(|| value.as_u64().filter(|v| *v != 0).map(|v| v.to_string()))
}

/// The message id, author id and display name every room event carries.
fn event_fields(data: &Value) -> Option<(String, String, &str)> {
    let message_id = id(&data["common"]["msgId"])?;
    let user = &data["user"];
    let author_id = id(&user["userId"]).or_else(|| id(&user["idStr"]))?;
    let author = user["nickname"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| user["uniqueId"].as_str())?;
    Some((message_id, author_id, author))
}

/// A room activity (gift, like, follow, share or join) as a chat entry with its event.
struct Activity {
    kind: &'static str,
    code: &'static str,
    item: Option<String>,
    count: Option<u64>,
    coins: u64,
}

fn activity(kind: &str, data: &Value) -> Option<Activity> {
    let number = |value: &Value| value.as_u64().or_else(|| value.as_str()?.parse().ok());
    let flag = |value: &Value| {
        value
            .as_bool()
            .unwrap_or_else(|| number(value).is_some_and(|n| n != 0))
    };
    match kind {
        "WebcastGiftMessage" => {
            let gift = &data["giftDetails"];
            // A streakable gift repeats while the streak runs; only its final event counts.
            if number(&gift["giftType"]) == Some(1) && !flag(&data["repeatEnd"]) {
                return None;
            }
            let name = super::clean(gift["giftName"].as_str().unwrap_or("Gift"), 80);
            let count = number(&data["repeatCount"]).unwrap_or(1).max(1);
            let coins = number(&gift["diamondCount"])
                .unwrap_or(0)
                .saturating_mul(count);
            Some(Activity {
                kind: "gift",
                code: "gift",
                item: Some(name),
                count: Some(count),
                coins,
            })
        }
        "WebcastLikeMessage" => {
            let count = number(&data["likeCount"]).unwrap_or(1).max(1);
            Some(Activity {
                kind: "like",
                code: "like",
                item: None,
                count: Some(count),
                coins: 0,
            })
        }
        "WebcastSocialMessage" => {
            let text = &data["common"]["displayText"];
            let key = [&text["key"], &text["displayType"], &data["action"]]
                .into_iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            let kind = if key.contains("follow") {
                "follow"
            } else if key.contains("share") {
                "share"
            } else {
                return None;
            };
            Some(Activity {
                kind,
                code: kind,
                item: None,
                count: None,
                coins: 0,
            })
        }
        "WebcastMemberMessage" => {
            let joined = number(&data["action"]) == Some(1)
                || data["action"].as_str().is_some_and(|a| a.contains("JOIN"));
            joined.then_some(Activity {
                kind: "join",
                code: "join",
                item: None,
                count: None,
                coins: 0,
            })
        }
        _ => None,
    }
}

fn connected(feed: &mut Feed) {
    feed.set_status(
        SLOT,
        "connected",
        "Reading TikTok LIVE chat via Euler Stream",
    );
    // Euler joins only a live room; the count follows in a room-stats event.
    if feed.viewers[SLOT].live.is_none() {
        feed.viewers[SLOT].live = Some(true);
        feed.viewers[SLOT].waiting_since = Some(std::time::Instant::now());
    }
}

/// One unreadable packet or event is counted and left out; the chat goes on. An oversized
/// payload or a changed schema version still ends it, because nothing after them would read.
fn apply(feed: &mut Feed, text: &str) -> Result<(), Failure> {
    if text.len() > MAX_BODY {
        return Err(Failure::protocol());
    }
    let packet: Value = serde_json::from_str(text).unwrap_or_default();
    let Some(events) = packet["messages"].as_array() else {
        feed.skip_malformed(SLOT);
        return Ok(());
    };
    if events.len() > 2000 {
        return Err(Failure::protocol());
    }
    for event in events {
        let Some(kind) = event["type"].as_str() else {
            feed.skip_malformed(SLOT);
            continue;
        };
        let data = &event["data"];
        match kind {
            "tiktok.connect" => connected(feed),
            "tiktok.disconnect" => {
                return Err(Failure::code(
                    data["reason"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .unwrap_or(4500),
                ))
            }
            "room.status" => match data["state"].as_str() {
                Some("connected") => connected(feed),
                Some("connecting" | "reconnecting") => {
                    feed.set_status(
                        SLOT,
                        "connecting",
                        "Connecting to TikTok LIVE via Euler Stream…",
                    );
                }
                Some("offline") => return Err(Failure::code(4404)),
                Some("ended") => return Err(Failure::code(4005)),
                Some("error") => {
                    return Err(Failure::code(
                        data["code"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .unwrap_or(4400),
                    ))
                }
                _ => feed.unknown_event(SLOT),
            },
            "WebcastChatMessage" => {
                let Some(((message_id, author_id, author), comment)) =
                    event_fields(data).zip(data["comment"].as_str())
                else {
                    feed.skip_malformed(SLOT);
                    continue;
                };
                // Receiving a valid room message also establishes upstream connectivity.
                connected(feed);
                feed.push("tiktok", &message_id, &author_id, author, comment);
                if let Some(login) = data["user"]["uniqueId"].as_str() {
                    feed.decorate("tiktok", &message_id, |entry| {
                        entry.login = super::clean(login, 80)
                            .trim_start_matches('@')
                            .to_lowercase()
                    });
                }
            }
            "WebcastImDeleteMessage" => {
                if let Some(ids) = data["deleteMsgIdsList"].as_array() {
                    let deleted: std::collections::HashSet<_> = ids.iter().filter_map(id).collect();
                    feed.snapshot
                        .messages
                        .retain(|m| m.source != "tiktok" || !deleted.contains(&m.id));
                }
                if let Some(ids) = data["deleteUserIdsList"].as_array() {
                    let deleted: std::collections::HashSet<_> = ids.iter().filter_map(id).collect();
                    feed.snapshot
                        .messages
                        .retain(|m| m.source != "tiktok" || !deleted.contains(&m.author_id));
                }
            }
            "WebcastControlMessage" => {
                if matches!(data["action"].as_i64(), Some(3 | 4))
                    || matches!(
                        data["action"].as_str(),
                        Some("CONTROL_ACTION_STREAM_ENDED" | "CONTROL_ACTION_STREAM_SUSPENDED")
                    )
                {
                    return Err(Failure::code(4005));
                }
            }
            "workerInfo" => {
                // A gateway connection is not a room join. Reject a silently changed schema.
                if data["schemaVersion"].as_str().is_some_and(|v| v != "v2") {
                    return Err(Failure::protocol());
                }
            }
            "decodeError" => feed.skip_malformed(SLOT),
            "WebcastRoomUserSeqMessage" => {
                // `total` (`viewerCount` in older schemas) is who watches now; `totalUser`
                // counts everyone who joined, so it is never read. int64 may arrive as text.
                if let Some(count) =
                    super::number(&data["total"]).or_else(|| super::number(&data["viewerCount"]))
                {
                    feed.set_viewers(SLOT, true, Some(count));
                }
            }
            "WebcastGiftMessage"
            | "WebcastLikeMessage"
            | "WebcastSocialMessage"
            | "WebcastMemberMessage" => {
                let Some((message_id, author_id, author)) = event_fields(data) else {
                    feed.skip_malformed(SLOT);
                    continue;
                };
                let Some(activity) = activity(kind, data) else {
                    continue;
                };
                connected(feed);
                // Likes and joins can arrive many times a second; keep them only where they show.
                // The rest always count towards the stream's summary, as on other platforms.
                if matches!(activity.kind, "like" | "join")
                    && !feed.wanted("tiktok", activity.kind, activity.coins)
                {
                    continue;
                }
                feed.push("tiktok", &message_id, &author_id, author, "");
                let login = data["user"]["uniqueId"].as_str().unwrap_or("");
                feed.decorate("tiktok", &message_id, |entry| {
                    if !login.is_empty() {
                        entry.login = super::clean(login, 80)
                            .trim_start_matches('@')
                            .to_lowercase();
                    }
                    entry.kind = activity.kind;
                    entry.coins = activity.coins;
                    let mut event = super::ChatEvent::new(activity.kind, activity.code);
                    event.count = activity.count;
                    event.item = activity.item;
                    entry.event = Some(event);
                });
            }
            _ => {} // Images, counts and unknown future event types are not chat.
        }
    }
    Ok(())
}

// unit: TikTok's chat socket faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::audience::Service;
    use serde_json::json;

    fn chat(message: &str, user: &str) -> Value {
        json!({"type":"WebcastChatMessage","data":{"common":{"msgId":message},"user":{"userId":user,"nickname":"<img src=x>"},"comment":"<script>plain text</script>"}})
    }
    fn bundle(events: Vec<Value>) -> String {
        json!({"messages":events}).to_string()
    }

    #[tokio::test]
    async fn room_transitions_update_the_broadcast_chat_summary() {
        for joined in [
            json!({"type":"tiktok.connect","data":{}}),
            json!({"type":"room.status","data":{"state":"connected"}}),
            chat("one", "viewer"),
        ] {
            let service = Service::new();
            super::super::status(&service.feed, SLOT, "waiting", "Waiting for TikTok LIVE").await;
            service.begin_summary().await;
            {
                let mut feed = service.feed.lock().await;
                apply(&mut feed, &bundle(vec![joined])).unwrap();
                assert_eq!(feed.snapshot.providers[SLOT].state, "connected");
                apply(
                    &mut feed,
                    &bundle(vec![
                        json!({"type":"room.status","data":{"state":"reconnecting"}}),
                    ]),
                )
                .unwrap();
            }
            let summary = service.end_summary().await;
            assert!(
                summary.connected[SLOT],
                "Last stream must record the observed room join"
            );
            assert!(summary.partial[SLOT]);
            assert_eq!(summary.last_state[SLOT].as_deref(), Some("connecting"));
        }
    }

    #[tokio::test]
    async fn room_stats_give_the_viewer_count_and_a_closed_room_clears_it() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        apply(
            &mut feed,
            &bundle(vec![json!({"type":"tiktok.connect","data":{}})]),
        )
        .unwrap();
        assert_eq!(feed.viewers[SLOT].live, Some(true));
        assert_eq!(feed.viewers[SLOT].count, None, "no count before room stats");
        assert!(!feed.viewers[SLOT].uncounted(), "one may still come");
        feed.viewers[SLOT].waiting_since = std::time::Instant::now()
            .checked_sub(super::super::FIRST_COUNT + std::time::Duration::from_secs(1));
        assert!(feed.viewers[SLOT].uncounted(), "a room without stats");
        // int64 may come as text; the cumulative totalUser is never the count.
        apply(
            &mut feed,
            &bundle(vec![json!({"type":"WebcastRoomUserSeqMessage","data":{"total":"1204","totalUser":"90000"}})]),
        )
        .unwrap();
        assert_eq!(feed.viewers[SLOT].count, Some(1204));
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"WebcastRoomUserSeqMessage","data":{"viewerCount":57}}),
            ]),
        )
        .unwrap();
        assert_eq!(
            feed.viewers[SLOT].count,
            Some(57),
            "older schemas name it viewerCount"
        );
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"room.status","data":{"state":"reconnecting"}}),
            ]),
        )
        .unwrap();
        assert_eq!(
            feed.shown_viewers()[SLOT].count,
            Some(57),
            "a reconnection keeps the count"
        );
        feed.viewers[SLOT].read_at = std::time::Instant::now()
            .checked_sub(super::super::VIEWERS_FRESH + std::time::Duration::from_secs(1));
        let old = feed.shown_viewers()[SLOT];
        assert_eq!((old.live, old.count), (None, None), "but not for long");
        assert!(old.uncounted());
        feed.set_status(SLOT, "waiting", "Waiting for TikTok LIVE");
        assert_eq!(feed.viewers[SLOT], Default::default());
    }

    #[tokio::test]
    async fn room_activity_becomes_chat_events_and_streaks_count_once() {
        let user = json!({"userId":"7","nickname":"Fan","uniqueId":"@Fan_1"});
        let event = |kind: &str, id: &str, extra: Value| {
            let mut data = json!({"common":{"msgId":id},"user":user});
            data.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            json!({"type":kind,"data":data})
        };
        let service = Service::new();
        service.begin_summary().await;
        let mut feed = service.feed.lock().await;
        let rose = json!({"giftName":"Rose","diamondCount":1,"giftType":1});
        apply(&mut feed, &bundle(vec![
            event("WebcastGiftMessage", "g1", json!({"giftDetails":rose,"repeatCount":3,"repeatEnd":0})),
            event("WebcastGiftMessage", "g2", json!({"giftDetails":rose,"repeatCount":5,"repeatEnd":1})),
            event("WebcastGiftMessage", "g3", json!({"giftDetails":{"giftName":"Lion","diamondCount":29999,"giftType":2},"repeatCount":1})),
            event("WebcastSocialMessage", "f", json!({"common":{"msgId":"f","displayText":{"key":"pm_main_follow_message_viewer_2"}}})),
            event("WebcastSocialMessage", "s", json!({"common":{"msgId":"s","displayText":{"key":"pm_mt_guidance_viewer_3_share"}}})),
            event("WebcastLikeMessage", "l", json!({"likeCount":15})),
            event("WebcastMemberMessage", "j", json!({"action":1})),
        ])).unwrap();
        let kinds: Vec<_> = feed
            .snapshot
            .messages
            .iter()
            .map(|m| (m.id.as_str(), m.kind, m.coins))
            .collect();
        // Likes and joins are hidden everywhere by default, so they are not kept.
        assert_eq!(
            kinds,
            [
                ("g2", "gift", 5),
                ("g3", "gift", 29999),
                ("f", "follow", 0),
                ("s", "share", 0)
            ]
        );
        let gift = &feed.snapshot.messages[0];
        let sent = gift.event.as_ref().unwrap();
        assert_eq!(
            (sent.code, sent.item.as_deref(), sent.count),
            ("gift", Some("Rose"), Some(5))
        );
        assert_eq!(gift.login, "fan_1");
        feed.settings.dock.kinds.insert("tiktok.like".into(), true);
        apply(
            &mut feed,
            &bundle(vec![event(
                "WebcastLikeMessage",
                "l2",
                json!({"likeCount":15}),
            )]),
        )
        .unwrap();
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "like");
        drop(feed);
        let summary = service.end_summary().await;
        assert_eq!(
            (
                summary.counts[SLOT].tiktok_gifts,
                summary.counts[SLOT].coins
            ),
            (2, 30004)
        );
    }

    #[tokio::test]
    async fn malformed_chat_in_a_bundle_does_not_hide_the_next_valid_message() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        apply(
            &mut feed,
            &bundle(vec![chat("0", "bad"), chat("good", "reader")]),
        )
        .unwrap();
        assert_eq!(feed.skipped_events[SLOT], 1);
        assert_eq!(feed.snapshot.providers[SLOT].state, "connected");
        assert_eq!(feed.snapshot.messages.len(), 1);
        assert_eq!(feed.snapshot.messages[0].id, "good");
    }

    #[tokio::test]
    async fn v2_chat_merges_deduplicates_and_moderates_without_touching_other_sources() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        feed.push("twitch", "9007199254740993", "u", "Twitch", "keep");
        feed.push("youtube", "9007199254740993", "u", "YouTube", "keep");
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"workerInfo","data":{"schemaVersion":"v2"}}),
            ]),
        )
        .unwrap();
        assert_eq!(
            feed.snapshot.providers[SLOT].state, "disconnected",
            "gateway metadata is not a room acknowledgment"
        );
        let message = chat("9007199254740993", "banned");
        apply(
            &mut feed,
            &bundle(vec![
                message.clone(),
                message.clone(),
                chat("second", "other"),
            ]),
        )
        .unwrap();
        assert_eq!(feed.snapshot.providers[SLOT].state, "connected");
        assert_eq!(feed.snapshot.messages.len(), 4);
        assert_eq!(feed.snapshot.messages[2].id, "9007199254740993");
        assert_eq!(
            feed.snapshot.messages[2].text,
            "<script>plain text</script>"
        );
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"WebcastImDeleteMessage","data":{"deleteUserIdsList":["banned"]}}),
                message,
            ]),
        )
        .unwrap();
        assert_eq!(feed.snapshot.messages.len(), 3);
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"WebcastImDeleteMessage","data":{"deleteMsgIdsList":["second"]}}),
            ]),
        )
        .unwrap();
        assert_eq!(feed.snapshot.messages.len(), 2);
        assert!(feed.snapshot.messages.iter().all(|m| m.source != "tiktok"));
    }

    #[tokio::test]
    async fn malformed_events_are_skipped_and_a_changed_or_oversized_payload_ends_the_chat() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        let odd = [
            "secret-fixture-key".to_owned(),
            "{}".into(),
            bundle(vec![json!({"data":{}})]),
            bundle(vec![json!({"type":"decodeError","data":{}})]),
        ];
        for payload in &odd {
            apply(&mut feed, payload).unwrap();
        }
        assert_eq!(feed.skipped_events[SLOT], odd.len() as u64);
        apply(
            &mut feed,
            &bundle(vec![
                json!({"type":"room.status","data":{"state":"new-state"}}),
            ]),
        )
        .unwrap();
        assert_eq!(feed.unknown_events[SLOT], 1);
        apply(&mut feed, &bundle(vec![chat("after", "viewer")])).unwrap();
        assert_eq!(feed.snapshot.messages.len(), 1, "the chat goes on");
        for payload in [
            bundle(vec![
                json!({"type":"workerInfo","data":{"schemaVersion":"v9"}}),
            ]),
            "x".repeat(MAX_BODY + 1),
            bundle(vec![json!({"type":"roomInfo","data":{}}); 2001]),
        ] {
            let failure = apply(&mut feed, &payload).unwrap_err();
            assert!(!failure.retry);
            assert!(!failure.message.contains("secret-fixture-key"));
        }
    }

    #[tokio::test]
    async fn socket_protocol_acknowledges_room_and_maps_terminal_auth_without_leaking_reason() {
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(Message::Text(
                    bundle(vec![
                        json!({"type":"tiktok.connect","data":{"agentId":"fixture"}}),
                        chat("0", "bad"),
                        chat("one", "reader"),
                    ])
                    .into(),
                ))
                .await
                .unwrap();
            socket
                .send(Message::Ping(b"probe".to_vec().into()))
                .await
                .unwrap();
            loop {
                match socket.next().await.unwrap().unwrap() {
                    Message::Pong(bytes) if bytes == b"probe"[..] => break,
                    Message::Ping(_) => socket.flush().await.unwrap(),
                    _ => {}
                }
            }
            socket
                .close(Some(CloseFrame {
                    code: CloseCode::Library(4401),
                    reason: "secret-fixture-key".into(),
                }))
                .await
                .unwrap();
            // Complete the close handshake instead of dropping a Windows TCP socket
            // with an unread heartbeat (which can reset the connection before 4401
            // reaches the reader and turn this fixture into a transient-I/O test).
            let _ = timeout(Duration::from_secs(2), async {
                while let Some(Ok(message)) = socket.next().await {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                }
            })
            .await;
        });
        let service = Service::new();
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}"))
            .await
            .unwrap();
        let failure = timeout(Duration::from_secs(3), session(socket, &service.feed))
            .await
            .unwrap()
            .unwrap_err();
        assert!(!failure.retry);
        assert!(failure.message.contains("API key"));
        assert!(!failure.message.contains("secret-fixture-key"));
        assert_eq!(service.snapshot().await.messages.len(), 1);
        assert_eq!(service.feed.lock().await.skipped_events[SLOT], 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn disconnect_cancels_only_tiktok_and_removes_only_its_history() {
        let service = Service::new();
        {
            let mut feed = service.feed.lock().await;
            for source in ["twitch", "youtube", "tiktok"] {
                feed.push(source, "one", "user", "name", "message");
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Ping(_)) {
                    let _ = socket.flush().await;
                }
            }
        });
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}"))
            .await
            .unwrap();
        let feed = service.feed.clone();
        let task = tokio::spawn(async move {
            let _ = session(socket, &feed).await;
        });
        let aborted = task.abort_handle();
        service.control.lock().await.tasks[SLOT] = Some(task);
        let other = tokio::spawn(std::future::pending::<()>());
        let other_handle = other.abort_handle();
        service.control.lock().await.tasks[0] = Some(other);
        service.disconnect("tiktok").await.unwrap();
        assert!(aborted.is_finished());
        assert!(!other_handle.is_finished());
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.messages.len(), 2);
        assert!(snapshot.messages.iter().all(|m| m.source != "tiktok"));
        assert_eq!(snapshot.providers[SLOT].state, "disconnected");
        service.disconnect("twitch").await.unwrap();
    }

    #[tokio::test]
    async fn close_codes_keep_auth_and_limits_terminal_and_transients_retryable() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        for (state, code) in [("offline", 4404), ("ended", 4005), ("error", 4429)] {
            let failure=apply(&mut feed,&bundle(vec![json!({"type":"room.status","data":{"state":state,"code":code,"message":"secret-fixture-key"}})])).unwrap_err();
            assert_eq!(failure.state, state);
            assert!(!failure.retry);
            assert!(!failure.message.contains("secret-fixture-key"));
        }
        assert!(Failure::code(4500).retry);
        // Keep a configured chat visible so its session key can be removed after a remote close.
        assert_eq!(Failure::code(1000).state, "ended");
        let failure=apply(&mut feed,&bundle(vec![json!({"type":"WebcastControlMessage","data":{"action":"CONTROL_ACTION_STREAM_ENDED"}})])).unwrap_err();
        assert_eq!(failure.state, "ended");
    }
    #[tokio::test(start_paused = true)]
    async fn offline_chat_waits_for_a_broadcast_then_backs_off_to_five_minutes() {
        use std::sync::{Arc, Mutex as StdMutex};
        for code in [4404, 4005] {
            let service = Service::new();
            let feed = service.feed.clone();
            let broadcasting = Arc::new(AtomicBool::new(false));
            let calls = Arc::new(StdMutex::new(Vec::new()));
            let (observed, live) = (calls.clone(), broadcasting.clone());
            let task = tokio::spawn(async move {
                run_with(&feed, &live, || {
                    let attempt = {
                        let mut calls = calls.lock().unwrap();
                        calls.push(Instant::now());
                        calls.len()
                    };
                    let feed = feed.clone();
                    async move {
                        if attempt < 7 {
                            Err(Failure::code(code))
                        } else {
                            super::super::status(&feed, SLOT, "connected", "Connected").await;
                            Ok(())
                        }
                    }
                })
                .await
            });
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            assert_eq!(
                observed.lock().unwrap().len(),
                1,
                "Mora left open while not streaming opens no Euler connections"
            );
            assert_eq!(service.snapshot().await.providers[SLOT].state, "waiting");
            broadcasting.store(true, Ordering::Relaxed);
            task.await.unwrap().unwrap();
            let calls = observed.lock().unwrap().clone();
            assert_eq!(calls.len(), 7);
            let first = (calls[1] - calls[0]).as_secs();
            assert!((6 * 3600 + 30..=6 * 3600 + 32).contains(&first), "{first}");
            let gaps: Vec<u64> = calls[1..]
                .windows(2)
                .map(|w| (w[1] - w[0]).as_secs())
                .collect();
            for (gap, expected) in gaps.iter().zip([60, 120, 240, 300, 300]) {
                assert!((expected..=expected + 1).contains(gap), "{gaps:?}");
            }
            assert_eq!(service.snapshot().await.providers[SLOT].state, "connected");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_key_euler_never_accepted_is_reported_as_rejected() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let rejected = || Failure::code(4401);
        // First attempt rejected: the caller withdraws the new key.
        let service = Service::new();
        let live = AtomicBool::new(true);
        let result = run_with(&service.feed, &live, || async { Err(rejected()) }).await;
        assert_eq!(result, Err(KEY_REJECTED));
        // Offline first, or connected first, proves the key; a later rejection keeps it.
        for accepted_first in ["offline", "connected"] {
            let service = Service::new();
            let calls = AtomicUsize::new(0);
            let feed = Arc::clone(&service.feed);
            // It never gives the key back; it tries again every two minutes and says why.
            let reader = run_with(&service.feed, &live, || {
                let attempt = calls.fetch_add(1, Ordering::Relaxed);
                let feed = feed.clone();
                async move {
                    match (attempt, accepted_first) {
                        (0, "offline") => Err(Failure::code(4404)),
                        (0, _) => {
                            super::super::status(&feed, SLOT, "connected", "Connected").await;
                            Err(Failure::connection())
                        }
                        _ => Err(rejected()),
                    }
                }
            });
            let ended = tokio::time::timeout(Duration::from_secs(590), reader).await;
            assert!(ended.is_err(), "{accepted_first}: {ended:?}");
            assert_eq!(calls.load(Ordering::Relaxed), 6, "{accepted_first}");
            let snapshot = service.snapshot().await;
            let provider = &snapshot.providers[SLOT];
            assert_eq!(
                (provider.state, provider.message.as_str()),
                ("error", KEY_REJECTED)
            );
        }
    }

    #[tokio::test]
    async fn inputs_are_validated_before_network_and_query_secrets_are_encoded() {
        let service = Service::new();
        for (channel, key) in [
            ("../other", "key"),
            ("x\r\nJOIN", "key"),
            ("channel", ""),
            ("channel", "bad\nkey"),
        ] {
            assert!(service
                .connect(Connect {
                    source: "tiktok".into(),
                    channel: channel.into(),
                    video: String::new(),
                    api_key: key.into(),
                    mode: String::new()
                })
                .await
                .is_err());
        }
        assert!(service
            .control
            .lock()
            .await
            .tasks
            .iter()
            .all(Option::is_none));
        let input = Connect {
            source: "tiktok".into(),
            channel: "Some.User".into(),
            video: String::new(),
            api_key: "fixture&uniqueId=other?secret".into(),
            mode: String::new(),
        };
        validate(&input).unwrap();
        let url = connection_url(&input).unwrap();
        assert_eq!(url.host_str(), Some("ws.eulerstream.com"));
        assert_eq!(url.scheme(), "wss");
        let params = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params.get("uniqueId").unwrap(), "some.user");
        assert_eq!(params.get("apiKey").unwrap(), input.api_key.as_str());
        assert_eq!(params.get("features.schemaVersion").unwrap(), "v2");
        let snapshot = serde_json::to_string(&service.snapshot().await).unwrap();
        assert!(!snapshot.contains(&input.api_key));
    }
}
