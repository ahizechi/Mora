//! Read-only public Kick website chat. This is not the official OAuth/webhook API.
//! Pusher v7 framing is documented; Kick's public room/event interface can change.
use super::{Feed, MAX_BODY};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

const SLOT: usize = 3;
// Kick's public Pusher application, not a user's credential. Kick rotated it in October
// 2026 (the old key now gets `4001 not in this cluster`), so each connection asks Kick's
// own negotiation endpoint first and uses this only when that request fails.
const PUSHER_KEY: &str = "34bf7a0ff419a2a775b9";
const PUSHER_CLUSTER: &str = "us2";

fn endpoint(key: &str, cluster: &str) -> String {
    format!("wss://ws-{cluster}.pusher.com/app/{key}?protocol=7&client=rust-mora&version=1.0")
}

/// The Pusher key and cluster from Kick's chat negotiation reply. The cluster becomes part
/// of a host name, so both values are held to short lowercase/alphanumeric forms.
fn pusher_credentials(value: &Value) -> Option<(String, String)> {
    value["data"]["connections"]
        .as_array()?
        .iter()
        .take(8)
        .find_map(|connection| {
            if connection["provider"] != "pusher" {
                return None;
            }
            let key = connection["credentials"]["app_key"].as_str()?;
            let cluster = connection["credentials"]["cluster"].as_str()?;
            let key_ok =
                (8..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric());
            let cluster_ok = (2..=16).contains(&cluster.len())
                && cluster
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
            (key_ok && cluster_ok).then(|| (key.to_owned(), cluster.to_owned()))
        })
}

/// Ask Kick which Pusher application serves this channel's chat; fall back to the known one.
async fn negotiate(http: &reqwest::Client, channel_id: Option<u64>) -> String {
    let asked = async {
        let id = channel_id?;
        let response = http
            .post(format!(
                "https://web.kick.com/api/v1/realtime/channels/{id}/chat/connection"
            ))
            .header("accept", "application/json")
            .json(&json!({"client":{"id":"mora","type":"web"},"capabilities":{"accepted_providers":[{"provider":"pusher"}]}}))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        pusher_credentials(&read_json(response).await.ok()?)
    };
    match timeout(Duration::from_secs(10), asked).await.ok().flatten() {
        Some((key, cluster)) => endpoint(&key, &cluster),
        None => {
            tracing::warn!("Kick chat negotiation failed; using the known Pusher application");
            endpoint(PUSHER_KEY, PUSHER_CLUSTER)
        }
    }
}

pub(super) fn validate(channel: &str) -> Result<(), String> {
    if channel.is_empty()
        || channel.len() > 100
        || !channel
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err("Enter a Kick channel name, without a link.".into());
    }
    Ok(())
}

#[derive(Debug)]
struct Failure {
    message: &'static str,
    retry: bool,
}
impl Failure {
    fn network() -> Self {
        Self {
            message: "Kick connection interrupted. Check your connection and connect again.",
            retry: true,
        }
    }
    fn protocol() -> Self {
        Self { message: "Kick's public chat interface returned an unsupported response. Connect again later.", retry: false }
    }
    fn http(code: u16) -> Self {
        match code {
            401 | 403 => Self { message: "Kick blocked the public channel lookup. Try again later; no sign-in or stream key is needed here.", retry: false },
            404 => Self { message: "Kick channel was not found. Check the channel name.", retry: false },
            429 => Self { message: "Kick rate limit reached. Wait before connecting again.", retry: false },
            500..=599 => Self::network(),
            _ => Self::protocol(),
        }
    }
    fn close(code: u16) -> Self {
        Self {
            message: "Kick chat closed the connection. Connect again to resume.",
            retry: matches!(code, 1001 | 1006 | 1011 | 4100..=4299),
        }
    }
}

/// How long to leave Kick alone after it refused a channel it served before.

#[derive(Debug)]
struct Channel {
    id: Option<u64>,
    room: u64,
    user_id: Option<String>,
    badges: Vec<(u16, reqwest::Url)>,
}

fn channel_badges(value: &Value) -> Vec<(u16, reqwest::Url)> {
    value["subscriber_badges"]
        .as_array()
        .into_iter()
        .flatten()
        .take(16)
        .filter_map(|item| {
            let months = super::number(&item["months"])
                .and_then(|n| u16::try_from(n).ok())?
                .min(1200);
            let url = reqwest::Url::parse(item["badge_image"]["src"].as_str()?).ok()?;
            super::emotes::kick_badge_url(&url).then_some((months, url))
        })
        .take(8)
        .collect()
}

async fn resolve(request: reqwest::RequestBuilder) -> Result<Channel, Failure> {
    let response = request.send().await.map_err(|_| Failure::network())?;
    if !response.status().is_success() {
        return Err(Failure::http(response.status().as_u16()));
    }
    let value = read_json(response).await?;
    let room = super::number(&value["chatroom"]["id"])
        .filter(|id| *id > 0)
        .ok_or_else(Failure::protocol)?;
    Ok(Channel {
        id: super::number(&value["id"]).filter(|id| *id > 0),
        room,
        user_id: super::number(&value["user_id"]).map(|id| id.to_string()),
        badges: channel_badges(&value),
    })
}

async fn read_json(mut response: reqwest::Response) -> Result<Value, Failure> {
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| Failure::network())? {
        if bytes.len() + part.len() > MAX_BODY {
            return Err(Failure::protocol());
        }
        bytes.extend_from_slice(&part);
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::protocol())
}

pub(super) async fn run(feed: &Arc<Mutex<Feed>>, channel: &str) -> Result<(), &'static str> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Mora/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "Could not initialize the Kick connection.")?;
    let mut failures = 0;
    // A channel that was read once exists and answered, so a later refusal is a passing one.
    let mut accepted = false;
    loop {
        let started = Instant::now();
        let result = async {
            let channel_data =
                resolve(http.get(format!("https://kick.com/api/v2/channels/{channel}"))).await?;
            if let Some(id) = &channel_data.user_id {
                super::start_emote_load(feed.clone(), "kick", id.clone()).await;
            }
            {
                let mut feed = feed.lock().await;
                feed.kick_art = feed.emotes.replace_kick_badges(channel_data.badges);
            }
            let endpoint = negotiate(&http, channel_data.id).await;
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_BODY))
                .max_frame_size(Some(MAX_BODY));
            let (socket, _) = timeout(
                Duration::from_secs(15),
                tokio_tungstenite::connect_async_with_config(
                    endpoint.as_str(),
                    Some(config),
                    false,
                ),
            )
            .await
            .map_err(|_| Failure::network())?
            .map_err(|_| Failure::network())?;
            session(socket, feed, channel_data.room).await
        }
        .await;
        let failure = match result {
            Ok(()) => return Ok(()),
            Err(failure) => failure,
        };
        accepted |= feed.lock().await.snapshot.providers[SLOT].state == "connected";
        if started.elapsed() >= super::SETTLED {
            failures = 0;
        }
        if !failure.retry && !accepted {
            return Err(failure.message);
        }
        super::status(
            feed,
            SLOT,
            "connecting",
            "Kick connection interrupted · reconnecting…",
        )
        .await;
        tokio::time::sleep(if failure.retry {
            super::retry_wait(failures)
        } else {
            super::SLOW_RETRY
        })
        .await;
        failures += 1;
    }
}

/// Kick's channel API reports who watches while the channel is live (`livestream` is null
/// offline). Read once a minute while the chat is connected; a failed read keeps the last count
/// for a while.
pub(super) async fn viewers_loop(feed: &Mutex<Feed>, channel: &str) {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Mora/", env!("CARGO_PKG_VERSION")))
        .build();
    let Ok(http) = http else {
        return std::future::pending().await;
    };
    loop {
        // The first read follows a connection within seconds; later ones once a minute.
        if feed.lock().await.snapshot.providers[SLOT].state != "connected" {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let read = async {
            let response = http
                .get(format!("https://kick.com/api/v2/channels/{channel}"))
                .send()
                .await
                .map_err(|_| Failure::network())?;
            if !response.status().is_success() {
                return Err(Failure::http(response.status().as_u16()));
            }
            read_json(response).await
        };
        let read = read.await;
        {
            let mut feed = feed.lock().await;
            if feed.snapshot.providers[SLOT].state == "connected" {
                if let Ok(value) = read {
                    let stream = &value["livestream"];
                    let live = stream.is_object() && stream["is_live"].as_bool() != Some(false);
                    feed.set_viewers(SLOT, live, super::number(&stream["viewer_count"]));
                } else {
                    feed.viewers_failed(SLOT);
                }
            }
        }
        super::next_viewers_read(feed, SLOT, 60).await;
    }
}

fn data(packet: &Value) -> Result<Value, Failure> {
    match &packet["data"] {
        Value::String(text) => serde_json::from_str(text).map_err(|_| Failure::protocol()),
        value @ Value::Object(_) => Ok(value.clone()),
        _ => Err(Failure::protocol()),
    }
}
fn identifier(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
}

fn chat_fields(value: &Value) -> Option<(String, String, &str, &str)> {
    let id = identifier(&value["id"])?;
    let user = identifier(&value["sender"]["id"])?;
    let name = value["sender"]["username"].as_str()?;
    let text = value["content"].as_str()?;
    Some((id, user, name, text))
}

fn apply(feed: &mut Feed, event: &str, value: &Value, room: u64) {
    match event {
        "App\\Events\\ChatMessageEvent" => {
            if value.get("chatroom_id").is_some()
                && super::number(&value["chatroom_id"]) != Some(room)
            {
                return;
            }
            let Some((id, user, name, text)) = chat_fields(value) else {
                feed.skip_malformed(SLOT);
                return;
            };
            let identity = super::identity::kick(&value["sender"]);
            feed.push_identity("kick", &id, &user, name, text, identity);
            feed.decorate("kick", &id, |entry| {
                if value["type"] == "celebration"
                    && value["metadata"]["celebration"]["type"] == "subscription_renewed"
                {
                    entry.kind = "sub";
                    let months = super::number(&value["metadata"]["celebration"]["total_months"]);
                    let mut event = super::ChatEvent::new("sub", "resub");
                    event.months = months;
                    entry.event = Some(event);
                }
                if value["type"] == "reply" {
                    entry.reply = Some(super::ChatReply {
                        author: super::clean(
                            value["metadata"]["original_sender"]["username"]
                                .as_str()
                                .unwrap_or(""),
                            80,
                        ),
                        excerpt: super::clean(
                            value["metadata"]["original_message"]["content"]
                                .as_str()
                                .unwrap_or(""),
                            160,
                        ),
                    });
                }
            });
            if value["type"] == "celebration"
                && value["metadata"]["celebration"]["type"] != "subscription_renewed"
            {
                feed.unknown_event(SLOT);
            }
            feed.rich_parts("kick", &id, super::parts::kick(text));
        }
        "App\\Events\\SubscriptionEvent" => {
            if value.get("chatroom_id").is_some()
                && super::number(&value["chatroom_id"]) != Some(room)
            {
                return;
            }
            let Some(name) = value["username"].as_str() else {
                feed.skip_malformed(SLOT);
                return;
            };
            let id = identifier(&value["id"])
                .unwrap_or_else(|| format!("sub:{room}:{name}:{}", value["created_at"]));
            feed.push("kick", &id, "", name, "");
            feed.decorate("kick", &id, |entry| {
                entry.kind = "sub";
                let months = super::number(&value["months"]).unwrap_or(1);
                let mut event = super::ChatEvent::new("sub", "sub");
                event.months = Some(months);
                entry.event = Some(event);
            });
        }
        "App\\Events\\MessageDeletedEvent" => {
            let Some(id) = identifier(&value["message"]["id"]) else {
                feed.skip_malformed(SLOT);
                return;
            };
            feed.snapshot
                .messages
                .retain(|m| m.source != "kick" || m.id != id);
        }
        "App\\Events\\UserBannedEvent" => {
            let Some(user) = identifier(&value["user"]["id"]) else {
                feed.skip_malformed(SLOT);
                return;
            };
            feed.remove_author("kick", &user);
        }
        "App\\Events\\ChatroomClearEvent" => feed.snapshot.messages.retain(|m| m.source != "kick"),
        _ => {} // No images, emote fetches, gifts or other provider actions.
    }
}

async fn send<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    value: Value,
) -> Result<(), Failure> {
    timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(value.to_string().into())),
    )
    .await
    .map_err(|_| Failure::network())?
    .map_err(|_| Failure::network())
}

async fn session<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut socket: tokio_tungstenite::WebSocketStream<S>,
    feed: &Mutex<Feed>,
    room: u64,
) -> Result<(), Failure> {
    let channel = format!("chatrooms.{room}.v2");
    let join_deadline = Instant::now() + Duration::from_secs(30);
    let mut established = false;
    let mut joined = false;
    let mut activity = Duration::from_secs(120);
    let mut last_frame = Instant::now();
    let mut ping_sent = false;
    loop {
        let deadline = if !joined {
            join_deadline
        } else {
            last_frame
                + if ping_sent {
                    Duration::from_secs(30)
                } else {
                    activity
                }
        };
        let next = match timeout_at(deadline, socket.next()).await {
            Ok(next) => next,
            Err(_) if joined && !ping_sent => {
                send(&mut socket, json!({"event":"pusher:ping","data":{}})).await?;
                ping_sent = true;
                last_frame = Instant::now();
                continue;
            }
            Err(_) => return Err(Failure::network()),
        };
        let frame = next
            .ok_or_else(Failure::network)?
            .map_err(|_| Failure::network())?;
        last_frame = Instant::now();
        ping_sent = false;
        match frame {
            Message::Text(text) => {
                if text.len() > MAX_BODY {
                    return Err(Failure::protocol());
                }
                let packet: Value = match serde_json::from_str(&text) {
                    Ok(packet) => packet,
                    Err(_) if joined => {
                        feed.lock().await.skip_malformed(SLOT);
                        continue;
                    }
                    Err(_) => return Err(Failure::protocol()),
                };
                let Some(event) = packet["event"].as_str() else {
                    if !joined {
                        return Err(Failure::protocol());
                    }
                    feed.lock().await.skip_malformed(SLOT);
                    continue;
                };
                match event {
                    "pusher:connection_established" if !established => {
                        let payload = data(&packet)?;
                        let seconds = payload["activity_timeout"]
                            .as_u64()
                            .filter(|n| *n > 0)
                            .ok_or_else(Failure::protocol)?;
                        activity = Duration::from_secs(seconds.min(120));
                        established = true;
                        send(&mut socket, json!({"event":"pusher:subscribe","data":{"auth":"","channel":channel}})).await?;
                    }
                    "pusher:ping" => {
                        send(&mut socket, json!({"event":"pusher:pong","data":{}})).await?
                    }
                    "pusher:pong" => {}
                    "pusher:error" => {
                        let payload = data(&packet)?;
                        return Err(Failure::close(
                            payload["code"]
                                .as_u64()
                                .and_then(|n| u16::try_from(n).ok())
                                .unwrap_or(4000),
                        ));
                    }
                    _ if packet["channel"].as_str() == Some(&channel) => {
                        if event == "pusher_internal:subscription_succeeded" && established {
                            joined = true;
                            super::status(
                                feed,
                                SLOT,
                                "connected",
                                "Reading public Kick chat · no sign-in",
                            )
                            .await;
                        } else if joined
                            && matches!(
                                event,
                                "App\\Events\\ChatMessageEvent"
                                    | "App\\Events\\MessageDeletedEvent"
                                    | "App\\Events\\UserBannedEvent"
                                    | "App\\Events\\ChatroomClearEvent"
                                    | "App\\Events\\SubscriptionEvent"
                            )
                        {
                            let mut feed = feed.lock().await;
                            match data(&packet) {
                                Ok(value) => apply(&mut feed, event, &value, room),
                                Err(_) => feed.skip_malformed(SLOT),
                            }
                        } else if joined && event.starts_with("App\\Events\\") {
                            feed.lock().await.unknown_event(SLOT);
                        }
                    }
                    _ => {}
                }
            }
            Message::Ping(_) => {
                timeout(Duration::from_secs(10), socket.flush())
                    .await
                    .map_err(|_| Failure::network())?
                    .map_err(|_| Failure::network())?;
            }
            Message::Close(frame) => {
                return Err(frame.map_or_else(Failure::network, |f| Failure::close(f.code.into())))
            }
            Message::Binary(_) => return Err(Failure::protocol()),
            _ => {}
        }
    }
}

// unit: Kick's pusher and API faked; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negotiated_pusher_app_is_used_only_when_well_formed() {
        let reply = |provider: &str, key: &str, cluster: &str| {
            json!({"data":{"connections":[
                {"provider":"centrifugo","credentials":{"app_key":"ignored0","cluster":"eu"}},
                {"provider":provider,"credentials":{"app_key":key,"cluster":cluster}}
            ],"mode":"websocket"},"message":"success"})
        };
        assert_eq!(
            pusher_credentials(&reply("pusher", "34bf7a0ff419a2a775b9", "us2")),
            Some(("34bf7a0ff419a2a775b9".into(), "us2".into()))
        );
        assert_eq!(
            endpoint("34bf7a0ff419a2a775b9", "us2"),
            "wss://ws-us2.pusher.com/app/34bf7a0ff419a2a775b9?protocol=7&client=rust-mora&version=1.0"
        );
        // The cluster is part of a host name: nothing may steer the socket elsewhere.
        for cluster in [
            "evil.example/",
            "us2.evil",
            "US2",
            "",
            "a",
            "x".repeat(17).as_str(),
        ] {
            assert_eq!(
                pusher_credentials(&reply("pusher", "34bf7a0ff419a2a775b9", cluster)),
                None,
                "{cluster}"
            );
        }
        for key in ["short", "34bf7a0f/../x", "key with space"] {
            assert_eq!(
                pusher_credentials(&reply("pusher", key, "us2")),
                None,
                "{key}"
            );
        }
        assert_eq!(
            pusher_credentials(&reply("ably", "34bf7a0ff419a2a775b9", "us2")),
            None
        );
        assert_eq!(
            pusher_credentials(&json!({"data":{"type":"Bad Request"}})),
            None
        );
    }
    #[tokio::test]
    async fn native_emotes_replies_and_subscriptions_are_cards() {
        let service = super::super::Service::new();
        let mut feed = service.feed.lock().await;
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &json!({"id":"one","chatroom_id":42,"sender":{"id":7,"username":"Viewer"},"content":"Hi [emote:123:Wave]","type":"reply","metadata":{"original_sender":{"username":"Mod"},"original_message":{"content":"Earlier"}}}),
            42,
        );
        let entry = feed.snapshot.messages.back().unwrap();
        assert_eq!(entry.text, "Hi [emote:123:Wave]");
        assert!(entry
            .parts
            .iter()
            .any(|part| part.kind == "emote" && part.text == "Wave"));
        assert_eq!(entry.reply.as_ref().unwrap().author, "Mod");
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &json!({"id":"renew","chatroom_id":42,"sender":{"id":8,"username":"Supporter"},"content":"back again","type":"celebration","metadata":{"celebration":{"type":"subscription_renewed","total_months":8}}}),
            42,
        );
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "sub");
        apply(
            &mut feed,
            "App\\Events\\SubscriptionEvent",
            &json!({"id":"sub-one","chatroom_id":42,"username":"Supporter","months":3}),
            42,
        );
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "sub");
    }
    use crate::audience::{Connect, Service};

    #[test]
    fn badge_urls_are_fixed_host_and_tiers_are_bounded() {
        let value = json!({"subscriber_badges":[
            {"months":1,"badge_image":{"src":"https://files.kick.com/badges/one.png"}},
            {"months":12,"badge_image":{"src":"https://files.kick.com/badges/year.webp"}},
            {"months":24,"badge_image":{"src":"https://evil.example/steal.png"}},
            {"months":36,"badge_image":{"src":"http://files.kick.com/unsafe.png"}}
        ]});
        let tiers = channel_badges(&value);
        assert_eq!(tiers.len(), 2);
        let service = Service::new();
        let mut feed = service.feed.blocking_lock();
        feed.kick_art = feed.emotes.replace_kick_badges(tiers);
        let identity = super::super::identity::kick(
            &json!({"identity":{"badges":[{"type":"subscriber","count":15}]}}),
        );
        feed.push_identity("kick", "m1", "u1", "viewer", "hi", identity);
        let key = feed.snapshot.messages.back().unwrap().badges[0]
            .image
            .clone()
            .unwrap();
        let Some(super::super::emotes::Fetch::Start(asset)) = feed.emotes.begin_fetch(&key) else {
            panic!("subscriber tier must resolve on demand")
        };
        assert_eq!(
            asset.url.as_str(),
            "https://files.kick.com/badges/year.webp"
        );
    }

    fn chat(id: &str, user: u64) -> Value {
        json!({"id":id,"chatroom_id":42,"content":"<script>pusher:error</script>","sender":{"id":user,"username":"Viewer"}})
    }
    fn event(kind: &str, channel: &str, data: Value) -> Message {
        Message::Text(
            json!({"event":kind,"channel":channel,"data":data.to_string()})
                .to_string()
                .into(),
        )
    }

    #[tokio::test]
    async fn kick_moderation_and_deduplication_do_not_touch_other_platforms() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        for source in ["twitch", "youtube", "tiktok"] {
            feed.push(source, "one", "7", "Viewer", "keep");
        }
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("one", 7),
            42,
        );
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("one", 7),
            42,
        );
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("two", 8),
            42,
        );
        assert_eq!(feed.snapshot.messages.len(), 5);
        apply(
            &mut feed,
            "App\\Events\\UserBannedEvent",
            &json!({"user":{"id":7}}),
            42,
        );
        assert_eq!(feed.snapshot.messages.len(), 4);
        apply(
            &mut feed,
            "App\\Events\\MessageDeletedEvent",
            &json!({"message":{"id":"two"}}),
            42,
        );
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("two", 8),
            42,
        );
        assert_eq!(feed.snapshot.messages.len(), 3);
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("three", 9),
            42,
        );
        apply(&mut feed, "App\\Events\\ChatroomClearEvent", &json!({}), 42);
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("three", 9),
            42,
        );
        assert_eq!(feed.snapshot.messages.len(), 3);
        apply(
            &mut feed,
            "App\\Events\\ChatMessageEvent",
            &chat("wrong-room", 10),
            99,
        );

        assert_eq!(feed.snapshot.messages.len(), 3);
    }

    #[tokio::test]
    async fn pusher_session_requires_correct_subscription_and_handles_both_keepalives() {
        let service = Service::new();
        super::super::status(&service.feed, SLOT, "connecting", "Connecting").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let observed = service.feed.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(event(
                    "pusher:connection_established",
                    "",
                    json!({"socket_id":"fixture","activity_timeout":120}),
                ))
                .await
                .unwrap();
            let request = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(request["event"], "pusher:subscribe");
            assert_eq!(request["data"]["channel"], "chatrooms.42.v2");
            socket
                .send(event(
                    "pusher_internal:subscription_succeeded",
                    "chatrooms.99.v2",
                    json!({}),
                ))
                .await
                .unwrap();
            socket
                .send(event(
                    "App\\Events\\ChatMessageEvent",
                    "chatrooms.99.v2",
                    chat("foreign", 7),
                ))
                .await
                .unwrap();
            socket
                .send(event("pusher:ping", "", json!({})))
                .await
                .unwrap();
            let reply = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&reply).unwrap()["event"],
                "pusher:pong"
            );
            assert_eq!(
                observed.lock().await.snapshot.providers[SLOT].state,
                "connecting"
            );
            socket
                .send(event(
                    "pusher_internal:subscription_succeeded",
                    "chatrooms.42.v2",
                    json!({}),
                ))
                .await
                .unwrap();
            socket
                .send(event(
                    "App\\Events\\ChatMessageEvent",
                    "chatrooms.42.v2",
                    json!({"id":"odd","sender":{},"content":"missing sender"}),
                ))
                .await
                .unwrap();
            socket
                .send(event(
                    "App\\Events\\ChatMessageEvent",
                    "chatrooms.42.v2",
                    chat("one", 7),
                ))
                .await
                .unwrap();
            socket
                .send(event(
                    "App\\Events\\FutureGiftEvent",
                    "chatrooms.42.v2",
                    json!({"secret":"must not render"}),
                ))
                .await
                .unwrap();
            socket
                .send(Message::Ping(b"fixture".to_vec().into()))
                .await
                .unwrap();
            assert!(matches!(
                socket.next().await.unwrap().unwrap(),
                Message::Pong(_)
            ));
            socket
                .send(event(
                    "pusher:error",
                    "",
                    json!({"code":4001,"message":"sensitive-remote-description"}),
                ))
                .await
                .unwrap();
        });
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}"))
            .await
            .unwrap();
        let failure = timeout(Duration::from_secs(3), session(socket, &service.feed, 42))
            .await
            .unwrap()
            .unwrap_err();
        assert!(!failure.retry);
        assert!(!failure.message.contains("sensitive-remote-description"));
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.providers[SLOT].state, "connected");
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(snapshot.messages[0].id, "one");
        assert_eq!(service.feed.lock().await.skipped_events[SLOT], 1);
        assert_eq!(service.feed.lock().await.unknown_events[SLOT], 1);
        assert!(!snapshot.messages[0].text.contains("must not render"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn channel_lookup_handles_errors_and_rejects_unusable_or_oversized_bodies() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (code, body, expected) in [
            (200, "{\"chatroom\":{\"id\":42}}".to_owned(), Some(42)),
            (200, "{}".into(), None),
            (403, "private-body".into(), None),
            (404, "private-body".into(), None),
            (429, "private-body".into(), None),
            (200, "x".repeat(MAX_BODY + 1), None),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 4096];
                let received = socket.read(&mut request).await.unwrap();
                assert!(
                    received > 0,
                    "the client sends an HTTP request before the fixture replies"
                );
                let _=socket.write_all(format!("HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await;
            });
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap();
            let result = resolve(http.get(format!("http://{address}"))).await;
            match expected {
                Some(room) => assert_eq!(result.unwrap().room, room),
                None => assert!(!result.unwrap_err().message.contains("private-body")),
            }
            server.await.unwrap();
        }
        assert!(!Failure::http(429).retry);
        assert!(Failure::http(503).retry);
    }

    #[tokio::test]
    async fn kick_disconnect_cancels_socket_without_clearing_other_sources() {
        let service = Service::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(_)) = socket.next().await {}
        });
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}"))
            .await
            .unwrap();
        let feed = service.feed.clone();
        service.control.lock().await.tasks[SLOT] = Some(tokio::spawn(async move {
            let _ = session(socket, &feed, 42).await;
        }));
        {
            let mut feed = service.feed.lock().await;
            for source in ["twitch", "youtube", "tiktok", "kick"] {
                feed.push(source, "one", "7", "Viewer", "keep");
            }
        }
        service.disconnect("kick").await.unwrap();
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.messages.len(), 3);
        assert_eq!(snapshot.providers[SLOT].state, "disconnected");
    }

    #[tokio::test]
    async fn invalid_channel_inputs_never_start_network_tasks() {
        let service = Service::new();
        for channel in [
            "",
            "../channel",
            "x?other=y",
            "https://kick.com.evil.invalid/name",
            "x\r\nHost: other",
        ] {
            assert!(service
                .connect(Connect {
                    source: "kick".into(),
                    channel: channel.into(),
                    video: String::new(),
                    api_key: String::new(),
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
        assert!(data(&json!({"data":"{"})).is_err());
        assert_eq!(data(&json!({"data":"{\"value\":7}"})).unwrap()["value"], 7);
    }
}
