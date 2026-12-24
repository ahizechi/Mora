//! Opt-in audience tools. Provider credentials never enter the frontend snapshot.
//! Euler and YouTube keys use separate Windows Credential Manager entries.
//! Channel names are remembered across restarts; keyless Twitch and Kick reconnect on start.
mod channels;
pub(crate) mod dock;
mod emotes;
mod identity;
mod input;
mod kick;
mod obs_dock;
mod obs_stream;
mod parts;
pub(crate) mod settings;
mod tiktok;
mod tiktok_key;
pub(crate) mod twitch_auth;
mod twitch_badges;
mod youtube_web;
use futures_util::{SinkExt, StreamExt};
use identity::{Art, Badge, Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

const LIMIT: usize = 200;
const MAX_BODY: usize = 2 * 1024 * 1024;
const SOURCES: [&str; 4] = ["twitch", "youtube", "tiktok", "kick"];
fn omit_false(value: &bool) -> bool {
    !*value
}
#[derive(Clone, Serialize)]
pub struct Entry {
    pub seq: u64,
    pub source: String,
    pub id: String,
    pub author: String,
    pub login: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    badges: Vec<Badge>,
    #[serde(skip_serializing)]
    author_id: String,
    pub text: String,
    pub parts: Vec<parts::Part>,
    pub kind: &'static str,
    pub coins: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<ChatEvent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<ChatReply>,
    #[serde(skip_serializing_if = "omit_false")]
    pub action: bool,
    #[serde(skip_serializing_if = "omit_false")]
    pub first_message: bool,
}
#[derive(Clone, Serialize)]
pub struct ChatEvent {
    pub kind: &'static str,
    /// What happened, as a stable code; each chat page words it in the viewer's language.
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub months: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    /// The gift's name (TikTok).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}
impl ChatEvent {
    fn new(kind: &'static str, code: &'static str) -> Self {
        Self {
            kind,
            code,
            amount: None,
            tier: None,
            months: None,
            count: None,
            recipient: None,
            item: None,
        }
    }
}
#[derive(Clone, Serialize)]
pub struct ChatReply {
    pub author: String,
    pub excerpt: String,
}
#[derive(Clone, Serialize)]
pub struct Provider {
    pub source: &'static str,
    pub state: &'static str,
    pub message: String,
    pub channel: Option<String>,
    pub has_session_key: bool,
    /// Which limit paused the chat: "daily" (YouTube quota) or "requests" (rate limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<&'static str>,
    #[serde(skip)]
    retry_at: Option<tokio::time::Instant>,
    pub retry_seconds: Option<u64>,
}
impl Provider {
    fn idle(source: &'static str) -> Self {
        Self {
            source,
            state: "disconnected",
            message: "Not connected".into(),
            channel: None,
            has_session_key: false,
            limit: None,
            retry_at: None,
            retry_seconds: None,
        }
    }
}
#[derive(Clone, Serialize)]
pub struct Snapshot {
    pub providers: [Provider; 4],
    pub messages: VecDeque<Entry>,
}
#[derive(Serialize)]
pub struct Update {
    pub overlay_enabled: bool,
    pub overlay_error: Option<&'static str>,
    /// What on-stream chat may show under the enabled outputs' platform rules.
    pub stream_policy: settings::StreamPolicy,
    /// The on-stream overlay omits platform logos.
    pub hide_marks: bool,
    pub name_style: &'static str,
    pub bubble_look: &'static str,
    pub identity_revision: u64,
    pub twitch_badge_status: String,
    pub channel_error: Option<&'static str>,
    pub settings_error: Option<&'static str>,
    pub settings: settings::ChatSettings,
    pub emote_status: std::collections::BTreeMap<String, String>,
    pub hidden_dock: usize,
    pub providers: [Provider; 4],
    /// Channels saved from an earlier run, for prefilling a chat that needs its key again.
    pub remembered: [Option<String>; 4],
    pub messages: VecDeque<Entry>,
    pub retained: Option<Vec<u64>>,
    pub cursor: Option<u64>,
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChatCounts {
    pub messages: u64,
    pub subs: u64,
    pub gift_events: u64,
    pub gifted: u64,
    pub raids: u64,
    pub bits: u64,
    pub super_chats: u64,
    pub super_stickers: u64,
    pub memberships: u64,
    pub tiktok_gifts: u64,
    pub coins: u64,
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ChatSummary {
    pub counts: [ChatCounts; 4],
    pub connected: [bool; 4],
    pub partial: [bool; 4],
    #[serde(default)]
    pub configured: [bool; 4],
    #[serde(default)]
    pub last_state: [Option<String>; 4],
    #[serde(default)]
    pub tiktok_last_issue: Option<String>,
    #[serde(default)]
    pub tiktok_attempts: u64,
    /// Viewers per platform while it streamed live; None where no count was read.
    #[serde(default)]
    pub viewers: [Option<ViewerSummary>; 4],
}
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ViewerSummary {
    pub average: u64,
    pub highest: u64,
}
#[derive(Default)]
struct ChatAccumulator {
    active: bool,
    last_seq: Option<u64>,
    summary: ChatSummary,
    /// Per platform: the sum of the counts sampled and how many samples, for the average.
    viewer_total: [u128; 4],
    viewer_samples: [u64; 4],
}
impl ChatAccumulator {
    fn begin(&mut self, providers: &[Provider; 4], remembered: &[Option<String>; 4]) {
        self.active = true;
        self.last_seq = None;
        self.summary = ChatSummary::default();
        self.viewer_total = [0; 4];
        self.viewer_samples = [0; 4];
        for (slot, provider) in providers.iter().enumerate() {
            self.summary.connected[slot] = provider.state == "connected";
            self.summary.configured[slot] =
                provider.channel.is_some() || remembered[slot].is_some();
            self.summary.last_state[slot] = Some(provider.state.to_owned());
        }
    }
    fn connection(&mut self, slot: usize, state: &str) {
        if !self.active {
            return;
        }
        self.summary.last_state[slot] = Some(state.to_owned());
        if state != "disconnected" {
            self.summary.configured[slot] = true;
        }
        if state == "connected" {
            if !self.summary.connected[slot] {
                self.summary.partial[slot] = true;
            }
            self.summary.connected[slot] = true;
        } else if self.summary.connected[slot] {
            self.summary.partial[slot] = true;
        }
    }
    fn entry(&mut self, entry: &Entry, add: bool) {
        if !self.active {
            return;
        }
        let Ok(slot) = index(&entry.source) else {
            return;
        };
        let c = &mut self.summary.counts[slot];
        let apply = |value: &mut u64, amount: u64| {
            *value = if add {
                value.saturating_add(amount)
            } else {
                value.saturating_sub(amount)
            };
        };
        match entry.kind {
            "msg" => apply(&mut c.messages, 1),
            "sub" => apply(&mut c.subs, 1),
            "gift" if entry.source == "tiktok" => {
                apply(&mut c.tiktok_gifts, 1);
                apply(&mut c.coins, entry.coins);
            }
            "gift" | "giftmember" => {
                apply(&mut c.gift_events, 1);
                apply(
                    &mut c.gifted,
                    entry.event.as_ref().and_then(|e| e.count).unwrap_or(1),
                );
            }
            "raid" => apply(&mut c.raids, 1),
            // A Bits badge's count is its tier, not Bits cheered.
            "bits" => apply(
                &mut c.bits,
                entry
                    .event
                    .as_ref()
                    .filter(|e| e.code == "bits")
                    .and_then(|e| e.count)
                    .unwrap_or(0),
            ),
            "superchat" => apply(&mut c.super_chats, 1),
            "sticker" => apply(&mut c.super_stickers, 1),
            "member" => apply(&mut c.memberships, 1),
            _ => {}
        }
    }
    /// One sample per tick of each streamed platform that reads live with a count, so the
    /// average weighs time evenly however often a platform reports.
    fn viewers(&mut self, viewers: &[Viewers; 4], outputs: &[&str]) {
        if !self.active {
            return;
        }
        for (slot, source) in SOURCES.iter().enumerate() {
            let (Some(true), Some(count)) = (viewers[slot].live, viewers[slot].count) else {
                continue;
            };
            if !outputs.contains(source) {
                continue;
            }
            self.viewer_total[slot] += u128::from(count);
            self.viewer_samples[slot] += 1;
            let stats = self.summary.viewers[slot].get_or_insert_with(ViewerSummary::default);
            stats.highest = stats.highest.max(count);
            stats.average = (self.viewer_total[slot] / u128::from(self.viewer_samples[slot]))
                .try_into()
                .unwrap_or(u64::MAX);
        }
    }
    fn end(&mut self) -> ChatSummary {
        self.active = false;
        self.last_seq = None;
        std::mem::take(&mut self.summary)
    }
}

#[derive(Debug, Clone, Copy)]
enum ReaderFailure {
    Transient(&'static str),
    /// A page Mora could not read. It may be a passing hiccup, so it is tried a few times.
    Unreadable(&'static str),
    Terminal(&'static str),
    Ended,
    KeyRejected,
    Reconnect,
    Quota,
    RateLimit,
}
// Shown only until a chat first connects, while Mora keeps trying.
const TWITCH_UNREACHABLE: &str = "Mora cannot reach Twitch chat and keeps trying.";
const YOUTUBE_UNREACHABLE: &str = "Mora cannot reach YouTube chat and keeps trying.";
const YOUTUBE_KEY_REJECTED: &str =
    "YouTube rejected the API key. Paste a valid YouTube Data API key.";
impl From<&'static str> for ReaderFailure {
    fn from(message: &'static str) -> Self {
        Self::Terminal(message)
    }
}
impl ReaderFailure {
    fn message(self) -> &'static str {
        match self {
            Self::Transient(s) | Self::Unreadable(s) | Self::Terminal(s) => s,
            Self::Ended => "This YouTube broadcast has ended.",
            Self::KeyRejected => YOUTUBE_KEY_REJECTED,
            Self::Reconnect => "Twitch is refreshing the chat connection.",
            Self::Quota => "Paused, daily limit reached. YouTube quota is used up; retry after it resets or use another project's key.",
            Self::RateLimit => "Paused, request limit reached. Wait before reconnecting YouTube.",
        }
    }
}
/// How long a chat reader waits before connecting again: 2 s, doubling to a minute, plus up to a
/// second so that the readers do not all return together. An interrupted chat keeps trying, so
/// one that lost the network comes back with it.
fn retry_wait(failures: u32) -> Duration {
    let jitter = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_millis();
    Duration::from_millis((2_000u64 << failures.min(5)).min(60_000) + u64::from(jitter))
}
/// A connection that lasted this long worked, so the next interruption starts from a short wait.
const SETTLED: Duration = Duration::from_secs(120);
/// A chat that connected once exists and let Mora in, so a later refusal is a passing one: it is
/// tried again after this long.
const SLOW_RETRY: Duration = Duration::from_secs(120);
/// How long an ended YouTube channel is left before Mora, still on air, looks for a new video.
const ENDED_RECHECK: Duration = Duration::from_secs(120);

async fn run_reader<F, R>(feed: &Mutex<Feed>, slot: usize, mut read: F) -> Result<(), &'static str>
where
    F: FnMut() -> R,
    R: std::future::Future<Output = Result<(), ReaderFailure>>,
{
    let (mut failures, mut unreadable, mut accepted) = (0u32, 0u32, false);
    let (mut broadcast_starts, follow_channel) = {
        let feed = feed.lock().await;
        (
            feed.broadcast_starts.subscribe(),
            slot == 1 && feed.youtube_follow_channel,
        )
    };
    loop {
        let generation = *broadcast_starts.borrow_and_update();
        let started = tokio::time::Instant::now();
        let error = match read().await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if matches!(error, ReaderFailure::Ended) {
            status(feed, slot, "ended", error.message()).await;
            if !follow_channel {
                return Ok(());
            }
            // A new broadcast reads the channel again; so does a new video while still on air.
            loop {
                let started = tokio::time::timeout(
                    ENDED_RECHECK,
                    broadcast_starts.wait_for(|next| *next != generation),
                )
                .await
                .map(|next| next.is_ok());
                match started {
                    Ok(true) => break,
                    Ok(false) => return Ok(()),
                    Err(_) if feed.lock().await.on_air() => break,
                    Err(_) => {}
                }
            }
            failures = 0;
            continue;
        }
        if matches!(error, ReaderFailure::KeyRejected) {
            return Err(error.message());
        }
        accepted |= feed.lock().await.snapshot.providers[slot].state == "connected";
        if started.elapsed() >= SETTLED {
            (failures, unreadable) = (0, 0);
        }
        if matches!(error, ReaderFailure::Unreadable(_)) {
            unreadable += 1;
        }
        if matches!(
            error,
            ReaderFailure::Terminal(_) | ReaderFailure::Quota | ReaderFailure::RateLimit
        ) || unreadable > 3
        {
            let limit = match error {
                ReaderFailure::Quota => Some("daily"),
                ReaderFailure::RateLimit => Some("requests"),
                _ => None,
            };
            {
                let mut feed = feed.lock().await;
                feed.set_status(
                    slot,
                    if limit.is_some() { "paused" } else { "error" },
                    error.message(),
                );
                feed.snapshot.providers[slot].limit = limit;
            }
            // The reason stays up while a chat that worked waits for its next try.
            if !accepted || matches!(error, ReaderFailure::Quota) {
                return Ok(());
            }
            tokio::time::sleep(SLOW_RETRY).await;
            continue;
        }
        let message = if accepted {
            "Chat connection interrupted · reconnecting…"
        } else {
            error.message()
        };
        status(feed, slot, "connecting", message).await;
        // Twitch asks for a new connection during maintenance; the first follows at once.
        if !matches!(error, ReaderFailure::Reconnect) || failures > 0 {
            tokio::time::sleep(retry_wait(failures)).await;
        }
        failures += 1;
    }
}

#[derive(Default)]
struct YoutubePoll {
    idle: u32,
}
struct HandleSchedule {
    first: bool,
    next: tokio::time::Instant,
}
impl HandleSchedule {
    fn new() -> Self {
        Self {
            first: true,
            next: tokio::time::Instant::now(),
        }
    }
}
impl YoutubePoll {
    fn delay(&mut self, provider_ms: u64, new_messages: bool) -> Duration {
        self.idle = if new_messages {
            0
        } else {
            (self.idle + 1).min(2)
        };
        Duration::from_millis(provider_ms.max(5_000 << self.idle))
    }
}
/// The broadcast as the viewers dock shows it: when Mora went on air, and which platforms'
/// outputs are retrying while it is on air.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Air {
    pub since: Option<std::time::Instant>,
    pub dropped: [bool; 4],
}
/// A platform's live audience, as Mora last read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Viewers {
    /// People watching now; None until the platform reports a count.
    pub count: Option<u64>,
    /// Whether the channel is live; None until known.
    pub live: Option<bool>,
    /// When Mora last read this, so an old count is never shown as current.
    #[serde(skip)]
    read_at: Option<std::time::Instant>,
    /// Reads are failing and nothing recent is left to show.
    #[serde(skip)]
    failed: bool,
    /// When a live room was joined whose count has not arrived yet.
    #[serde(skip)]
    waiting_since: Option<std::time::Instant>,
}
/// How long a joined room may take to report its first count before none is expected.
const FIRST_COUNT: Duration = Duration::from_secs(60);
/// How long a count is shown after its last successful read: three minutes covers a
/// reconnection or a missed read or two.
const VIEWERS_FRESH: Duration = Duration::from_secs(180);
impl Viewers {
    /// The count as shown now: one that stopped updating is no longer known.
    fn current(self) -> Self {
        if self.read_at.is_some_and(|at| at.elapsed() > VIEWERS_FRESH) {
            return Self {
                failed: true,
                ..Self::default()
            };
        }
        self
    }
    /// The platform gave no count (the streamer hides it, or reads fail), so none is coming.
    fn uncounted(self) -> bool {
        self.count.is_none()
            && self.live != Some(false)
            && (self.failed
                || self.read_at.is_some()
                || self
                    .waiting_since
                    .is_some_and(|at| at.elapsed() > FIRST_COUNT))
    }
}

struct Feed {
    snapshot: Snapshot,
    viewers: [Viewers; 4],
    /// The keyless or keyed YouTube reader's current video, for its viewer count.
    youtube_video: Option<String>,
    air: Air,
    broadcast_starts: tokio::sync::watch::Sender<u64>,
    youtube_follow_channel: bool,
    kick_art: Vec<Art>,
    twitch_art: twitch_badges::Catalogue,
    twitch_sign_in_generation: u64,
    twitch_badge_status: String,
    settings_error: Option<&'static str>,
    name_style: &'static str,
    bubble_look: &'static str,
    identity_revision: u64,
    seq: u64,
    seen: [VecDeque<String>; 4],
    skipped_events: [u64; 4],
    unknown_events: [u64; 4],
    tiktok_last_issue: Option<&'static str>,
    gift_batches: VecDeque<String>,
    /// Services of the enabled outputs; on-stream chat follows their platform rules.
    stream_outputs: Vec<&'static str>,
    settings: settings::ChatSettings,
    emotes: emotes::Registry,
    emote_ids: [Option<String>; 4],
    emote_generation: [u64; 4],
    summary: ChatAccumulator,
}
impl Feed {
    fn set_status(&mut self, slot: usize, state: &'static str, message: impl Into<String>) {
        let provider = &mut self.snapshot.providers[slot];
        provider.state = state;
        provider.message = message.into();
        provider.limit = None;
        provider.retry_at = None;
        self.summary.connection(slot, state);
        if !matches!(state, "connected" | "connecting") {
            // A count belongs to the session that read it; a reconnection keeps it a while.
            self.viewers[slot] = Viewers::default();
        }
    }
    fn set_viewers(&mut self, slot: usize, live: bool, count: Option<u64>) {
        self.viewers[slot] = Viewers {
            count: count.filter(|_| live),
            live: Some(live),
            read_at: Some(std::time::Instant::now()),
            failed: false,
            waiting_since: None,
        };
    }
    /// A read that failed keeps the last count until it is too old to show.
    fn viewers_failed(&mut self, slot: usize) {
        self.viewers[slot].failed = true;
    }
    /// Whether an output is streaming.
    fn on_air(&self) -> bool {
        self.air.since.is_some()
    }
    fn shown_viewers(&self) -> [Viewers; 4] {
        self.viewers.map(Viewers::current)
    }

    fn begin_badge_refresh(&mut self, sign_in_generation: u64) {
        if self.twitch_sign_in_generation != sign_in_generation {
            self.twitch_art.clear();
            self.emotes.replace_badges(Default::default());
            self.twitch_sign_in_generation = sign_in_generation;
            apply_twitch_art(self);
        }
    }
    fn skip_malformed(&mut self, slot: usize) {
        self.skipped_events[slot] = self.skipped_events[slot].saturating_add(1);
        let count = self.skipped_events[slot];
        // A changing third-party schema must be visible in release logs without
        // writing viewer content or flooding a log on a busy channel.
        if count.is_power_of_two() {
            tracing::warn!(
                source = SOURCES[slot],
                skipped_total = count,
                "chat event skipped after invalid fields"
            );
        }
    }
    fn unknown_event(&mut self, slot: usize) {
        self.unknown_events[slot] = self.unknown_events[slot].saturating_add(1);
        let count = self.unknown_events[slot];
        if count.is_power_of_two() {
            tracing::warn!(
                source = SOURCES[slot],
                unknown_total = count,
                "unmapped chat event skipped"
            );
        }
    }
    fn update(&self, after: Option<u64>, limit: usize, surface: &str) -> Update {
        let cursor = after.filter(|seq| *seq <= self.seq).unwrap_or(0);
        let policy = self.stream_policy();
        let shown = |m: &&Entry, surface: &str| {
            !self.settings.hides(&m.login)
                && match surface {
                    "stream" => {
                        policy.allowed.contains(&m.source.as_str())
                            && self.settings.on_stream.shown(&m.source, m.kind, m.coins)
                    }
                    "tiktok-overlay" => {
                        m.source == "tiktok"
                            && self.settings.on_stream.shown(&m.source, m.kind, m.coins)
                    }
                    _ => self.settings.dock.shown(&m.source, m.kind, m.coins),
                }
        };
        let all = &self.snapshot.messages;
        let visible: Vec<_> = all.iter().filter(|m| shown(m, surface)).collect();
        let start = visible.len().saturating_sub(limit);
        let visible = &visible[start..];
        Update {
            overlay_enabled: false,
            overlay_error: None,
            hide_marks: self.settings.hide_marks_on_stream,
            stream_policy: policy.clone(),
            name_style: self.name_style,
            bubble_look: self.bubble_look,
            identity_revision: self.identity_revision,
            twitch_badge_status: self.twitch_badge_status.clone(),
            channel_error: None,
            settings_error: self.settings_error,
            settings: self.settings.resolved(),
            emote_status: self.emotes.status.clone(),
            hidden_dock: all.iter().filter(|m| !shown(m, "dock")).count(),
            providers: self.snapshot.providers.clone().map(|mut provider| {
                provider.retry_seconds = provider.retry_at.map(|when| {
                    when.saturating_duration_since(tokio::time::Instant::now())
                        .as_millis()
                        .div_ceil(1000) as u64
                });
                provider
            }),
            remembered: Default::default(),
            messages: visible
                .iter()
                .filter(|m| m.seq > cursor)
                .cloned()
                .cloned()
                .collect(),
            retained: (limit > 0).then(|| visible.iter().map(|m| m.seq).collect()),
            cursor: (limit > 0).then_some(self.seq),
        }
    }

    fn stream_policy(&self) -> settings::StreamPolicy {
        // The generic OBS link may be captured by a Twitch stream outside this relay.
        let mut outputs = self.stream_outputs.clone();
        if !outputs.contains(&"twitch") {
            outputs.push("twitch");
        }
        self.settings
            .stream_policy(&outputs, self.name_style == "original")
    }

    fn push(&mut self, source: &str, id: &str, author_id: &str, author: &str, text: &str) {
        self.push_identity(source, id, author_id, author, text, (None, Vec::new()));
    }
    fn push_identity(
        &mut self,
        source: &str,
        id: &str,
        author_id: &str,
        author: &str,
        text: &str,
        identity: (Option<String>, Vec<Badge>),
    ) {
        let (color, mut badges) = identity;
        if source == "kick" {
            for badge in &mut badges {
                if badge.kind == Kind::Subscriber {
                    if let Some(months) = badge.value {
                        badge.image = self
                            .kick_art
                            .iter()
                            .filter(|tier| tier.months <= months)
                            .max_by_key(|tier| tier.months)
                            .map(|tier| tier.image.clone());
                    }
                }
            }
        }
        if source == "twitch" {
            for badge in &mut badges {
                if let Some(version) = &badge.version {
                    let art = badge
                        .set_id
                        .as_ref()
                        .and_then(|set| self.twitch_art.get(&(set.clone(), version.clone())));
                    badge.image = art.map(|art| art.image.clone());
                    badge.title = art.map(|art| art.title.clone());
                }
            }
        }
        let id = clean(id, 256);
        let Ok(slot) = index(source) else { return };
        let seen = &mut self.seen[slot];
        if id.is_empty() || seen.contains(&id) {
            return;
        }
        seen.push_back(id.clone());
        while seen.len() > LIMIT * 2 {
            seen.pop_front();
        }
        self.seq += 1;
        self.snapshot.messages.push_back(Entry {
            seq: self.seq,
            source: source.into(),
            id,
            author: clean(author, 80),
            login: clean(author, 80).to_lowercase(),
            color,
            badges,
            author_id: clean(author_id, 256),
            text: clean(text, 2000),
            parts: self.emotes.enrich(
                source,
                vec![parts::Part::text(clean(text, 2000))],
                &self.settings.emote_providers,
            ),
            kind: "msg",
            coins: 0,
            event: None,
            reply: None,
            action: false,
            first_message: false,
        });
        if self.summary.active {
            if let Some(entry) = self.snapshot.messages.back() {
                self.summary.last_seq = Some(entry.seq);
                self.summary.entry(entry, true);
            }
        }
        while self.snapshot.messages.len() > LIMIT {
            self.snapshot.messages.pop_front();
        }
    }
    fn decorate(&mut self, source: &str, id: &str, update: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.snapshot.messages.back_mut() {
            if entry.source == source && entry.id == id {
                let counted = self.summary.active && self.summary.last_seq == Some(entry.seq);
                if counted {
                    self.summary.entry(entry, false);
                }
                update(entry);
                if counted {
                    self.summary.entry(entry, true);
                }
            }
        }
    }
    fn rich_parts(&mut self, source: &str, id: &str, parts: Vec<parts::Part>) {
        let parts = self
            .emotes
            .enrich(source, parts, &self.settings.emote_providers);
        self.decorate(source, id, |entry| entry.parts = parts);
    }
    fn refresh_parts(&mut self, source: &str) {
        let enabled = self.settings.emote_providers.clone();
        let changes: Vec<_> =
            self.snapshot
                .messages
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.source == source)
                .map(|(index, entry)| {
                    let parts =
                        entry
                            .parts
                            .iter()
                            .cloned()
                            .map(|part| {
                                if part.provider.as_deref().is_some_and(|provider| {
                                    ["7tv", "bttv", "ffz"].contains(&provider)
                                }) {
                                    parts::Part::text(part.text)
                                } else {
                                    part
                                }
                            })
                            .collect();
                    (index, parts)
                })
                .collect();
        for (index, parts) in changes {
            self.snapshot.messages[index].parts = self.emotes.enrich(source, parts, &enabled);
        }
        self.identity_revision = self.identity_revision.wrapping_add(1);
    }
    fn clear_source(&mut self, source: &str) {
        self.emotes.clear_source(source);
        if let Ok(slot) = index(source) {
            self.emote_ids[slot] = None;
            self.emote_generation[slot] = self.emote_generation[slot].wrapping_add(1);
        }
        if source == "kick" {
            self.kick_art.clear();
        } else if source == "twitch" {
            self.twitch_art.clear();

            self.twitch_badge_status.clear();
        }
        self.snapshot.messages.retain(|m| m.source != source);
        if let Ok(slot) = index(source) {
            self.seen[slot].clear();
        }
    }
    /// Whether any chat surface would show this kind of entry.
    fn wanted(&self, source: &str, kind: &str, coins: u64) -> bool {
        self.settings.dock.shown(source, kind, coins)
            || self.settings.on_stream.shown(source, kind, coins)
    }
    fn remove(&mut self, source: &str, id: &str) {
        self.snapshot
            .messages
            .retain(|m| m.source != source || m.id != id);
    }
    fn remove_author(&mut self, source: &str, author_id: &str) {
        if !author_id.is_empty() {
            self.snapshot
                .messages
                .retain(|m| m.source != source || m.author_id != author_id);
        }
    }
}
struct Control {
    tasks: [Option<tokio::task::JoinHandle<()>>; 4],
    keys: [Option<String>; 4],
    server: Option<tokio::task::JoinHandle<()>>,
    url: Option<String>,
    overlay_error: Option<&'static str>,
}
pub struct Service {
    language: crate::language::Language,
    feed: Arc<Mutex<Feed>>,
    control: Mutex<Control>,
    twitch_auth: Arc<twitch_auth::TwitchAuth>,
    tiktok_key: Arc<tiktok_key::Keys>,
    youtube_key: Arc<tiktok_key::Keys>,
    dock: dock::Dock,
    channels: Arc<std::sync::Mutex<channels::Channels>>,
    settings_store: std::sync::Mutex<settings::Store>,
    settings_mutation: Mutex<()>,
    broadcasting: Arc<std::sync::atomic::AtomicBool>,
    broadcast_starts: tokio::sync::watch::Sender<u64>,
    /// Keeps the Chat on stream link stable across restarts, like the dock's.
    overlay_store: Arc<dyn dock::TokenStore>,
    /// Ports Chat on stream tries in order (tests use their own so they cannot collide).
    overlay_ports: Vec<u16>,
}
const OVERLAY_ACCOUNT: &str = "audience-overlay-token-v1";
/// Chat's Windows Credential Manager accounts.
pub(crate) const ACCOUNTS: [&str; 5] = [
    dock::TOKEN_ACCOUNT,
    OVERLAY_ACCOUNT,
    tiktok_key::ACCOUNT,
    tiktok_key::YOUTUBE_ACCOUNT,
    twitch_auth::CREDENTIAL,
];
/// Fixed loopback ports for Chat on stream, so an OBS Browser source survives restarts.
fn overlay_ports() -> [u16; 3] {
    let base = crate::flavour::config().chat_port + 3;
    [base, base + 1, base + 2]
}
#[cfg(not(test))]
fn default_overlay_store() -> Arc<dyn dock::TokenStore> {
    Arc::new(dock::CredentialStore(OVERLAY_ACCOUNT))
}
#[cfg(test)]
fn default_overlay_store() -> Arc<dyn dock::TokenStore> {
    Arc::new(dock::MemoryStore::default())
}
/// Whether any process named `executable` runs, and the full paths of those Mora may query.
/// A path it cannot read (another user's process) still counts as running.
#[cfg(windows)]
fn windows_process_paths(executable: &str) -> Option<(bool, Vec<std::path::PathBuf>)> {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut running = false;
    let mut paths = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let end = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(executable) {
            running = true;
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            if !process.is_null() {
                let mut buffer = [0u16; 32768];
                let mut length = buffer.len() as u32;
                if unsafe {
                    QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length)
                } != 0
                {
                    use std::os::windows::ffi::OsStringExt;
                    paths.push(std::ffi::OsString::from_wide(&buffer[..length as usize]).into());
                }
                unsafe {
                    let _ = CloseHandle(process);
                }
            }
        }
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    Some((running, paths))
}

/// Whether OBS is open, and which OBS to edit: the running one (recorded in `memory`, so a
/// portable OBS is still found after it closes), else the last one Mora saw.
fn observe_obs(memory: &std::path::Path) -> (Result<bool, String>, Option<std::path::PathBuf>) {
    #[cfg(windows)]
    {
        match windows_process_paths("obs64.exe") {
            Some((running, paths)) => {
                if let Some(path) = paths.first() {
                    obs_dock::remember(memory, path);
                }
                let obs = paths
                    .into_iter()
                    .next()
                    .or_else(|| obs_dock::recall(memory));
                (Ok(running), obs)
            }
            None => (
                Err("Could not check whether OBS is open.".to_string()),
                obs_dock::recall(memory),
            ),
        }
    }
}
pub use obs_stream::{Status as ObsStreamStatus, Target as ObsStreamTarget};

/// Whether the streamer's OBS profile already sends to Mora.
pub async fn obs_stream_status(
    appdata: std::path::PathBuf,
    memory: std::path::PathBuf,
    target: ObsStreamTarget,
) -> Result<ObsStreamStatus, String> {
    tokio::task::spawn_blocking(move || {
        let (_, obs) = observe_obs(&memory);
        obs_stream::status(&appdata, obs.as_deref(), &target)
    })
    .await
    .map_err(|_| "Could not read OBS settings.")?
}

/// Points the streamer's OBS profile at Mora while OBS is closed.
pub async fn obs_stream_set_up(
    appdata: std::path::PathBuf,
    memory: std::path::PathBuf,
    target: ObsStreamTarget,
) -> Result<&'static str, String> {
    tokio::task::spawn_blocking(move || {
        obs_stream::set_up(&appdata, &target, || observe_obs(&memory)).map(add_result)
    })
    .await
    .map_err(|_| "Could not update OBS settings.")?
}

fn add_result(result: obs_dock::AddResult) -> &'static str {
    match result {
        obs_dock::AddResult::Added => "added",
        obs_dock::AddResult::AlreadyAdded => "already",
        obs_dock::AddResult::ObsOpen => "obs_open",
    }
}

/// The saved chat look; `None` until chosen, so the panel imports its old browser values once.
#[derive(Serialize)]
pub struct Look {
    pub name_style: Option<String>,
    pub bubble_look: Option<String>,
    pub dock_look: Option<String>,
    pub viewers_show: Option<String>,
}
#[derive(Deserialize)]
pub struct Connect {
    pub source: String,
    pub channel: String,
    pub video: String,
    pub api_key: String,
    #[serde(default)]
    pub mode: String,
}
impl Service {
    pub fn production(language: crate::language::Language) -> Self {
        let mut service = Self::with_stores(
            Arc::new(dock::DOCK_TOKEN),
            Arc::new(tiktok_key::Credentials::default()),
        );
        service.language = language;
        service.dock.language = language;
        service
    }
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_store(Arc::new(dock::MemoryStore::default()))
    }
    #[cfg(test)]
    fn with_store(store: Arc<dyn dock::TokenStore>) -> Self {
        Self::with_stores(store, Arc::new(tiktok_key::MemoryStore::default()))
    }
    fn with_stores(
        store: Arc<dyn dock::TokenStore>,
        tiktok_key: Arc<dyn tiktok_key::Store>,
    ) -> Self {
        let broadcast_starts = tokio::sync::watch::channel(0).0;
        Self {
            feed: Arc::new(Mutex::new(Feed {
                broadcast_starts: broadcast_starts.clone(),
                youtube_follow_channel: false,
                snapshot: Snapshot {
                    providers: SOURCES.map(Provider::idle),
                    messages: VecDeque::new(),
                },
                kick_art: Vec::new(),
                twitch_art: Default::default(),
                twitch_sign_in_generation: 0,
                twitch_badge_status: String::new(),
                settings_error: None,
                name_style: "platform",
                bubble_look: "dark",
                identity_revision: 0,
                seq: 0,
                seen: std::array::from_fn(|_| VecDeque::new()),
                skipped_events: [0; 4],
                unknown_events: [0; 4],
                tiktok_last_issue: None,
                viewers: Default::default(),
                youtube_video: None,
                air: Air::default(),
                gift_batches: VecDeque::new(),
                stream_outputs: Vec::new(),
                settings: settings::ChatSettings::default(),
                emotes: emotes::Registry::new(),
                emote_ids: Default::default(),
                emote_generation: [0; 4],
                summary: ChatAccumulator::default(),
            })),
            control: Mutex::new(Control {
                tasks: [None, None, None, None],
                keys: [None, None, None, None],
                server: None,
                url: None,
                overlay_error: None,
            }),
            #[cfg(not(test))]
            twitch_auth: Arc::new(twitch_auth::TwitchAuth::new()),
            #[cfg(test)]
            twitch_auth: Arc::new(twitch_auth::TwitchAuth::in_memory()),
            tiktok_key: tiktok_key::Keys::new(tiktok_key),
            #[cfg(not(test))]
            youtube_key: tiktok_key::Keys::new(Arc::new(tiktok_key::Credentials::youtube())),
            #[cfg(test)]
            youtube_key: tiktok_key::Keys::new(Arc::new(tiktok_key::MemoryStore::default())),
            language: Default::default(),
            dock: dock::Dock::new(store),
            channels: Arc::new(std::sync::Mutex::new(channels::Channels::default())),
            settings_store: std::sync::Mutex::new(settings::Store::new()),
            settings_mutation: Mutex::new(()),
            broadcasting: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            broadcast_starts,
            overlay_store: default_overlay_store(),
            overlay_ports: if cfg!(test) {
                vec![0]
            } else {
                overlay_ports().to_vec()
            },
        }
    }
    /// Loads the channels saved in app data. Call once at startup, before `resume`.
    pub fn remember_at(&self, path: std::path::PathBuf) {
        *self.channels.lock().unwrap_or_else(|e| e.into_inner()) = channels::Channels::load(path);
    }
    pub async fn settings_at(&self, path: std::path::PathBuf) {
        let (settings, error) = {
            let mut store = self
                .settings_store
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let settings = store.load(path);
            (settings, store.load_error())
        };
        let dock_look = settings.dock_look.clone().unwrap_or_else(|| "dark".into());
        {
            let mut feed = self.feed.lock().await;
            feed.name_style = match settings.name_style.as_deref() {
                Some("original") => "original",
                _ => "platform",
            };
            feed.bubble_look = match settings.bubble_look.as_deref() {
                Some("light") => "light",
                _ => "dark",
            };
            feed.settings = settings;
            feed.settings_error = error;
        }
        // Validated on load, so this cannot fail; the dock keeps dark if it somehow did.
        let _ = self.dock.set_look(&dock_look).await;
    }
    /// Chat settings and channel names for a settings backup. Neither holds a key.
    pub async fn backup(&self) -> (settings::ChatSettings, BTreeMap<String, String>) {
        let settings = self.feed.lock().await.settings.clone();
        let channels = SOURCES
            .iter()
            .zip(self.remembered())
            .filter_map(|(source, channel)| Some((source.to_string(), channel?)))
            .collect();
        (settings, channels)
    }
    /// Saves a backup's chat settings and channels; Mora restarts next and connects them.
    pub async fn restore_backup(
        &self,
        mut settings: settings::ChatSettings,
        channels: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.save_owned(|current| {
            // The port belongs to this PC's OBS source.
            settings.on_stream_port = current.on_stream_port;
            *current = settings;
        })
        .await?;
        for (slot, source) in SOURCES.iter().enumerate() {
            self.remember(slot, channels.get(*source).cloned())?;
        }
        Ok(())
    }
    /// The saved chat look, `None` where nothing has been chosen yet.
    pub async fn look(&self) -> Look {
        let feed = self.feed.lock().await;
        Look {
            name_style: feed.settings.name_style.clone(),
            bubble_look: feed.settings.bubble_look.clone(),
            dock_look: feed.settings.dock_look.clone(),
            viewers_show: feed.settings.viewers_show.clone(),
        }
    }
    /// Change and save chat settings that only their own commands own (the look and the
    /// Chat on stream switch). Unchanged values skip the write.
    async fn save_owned(
        &self,
        change: impl FnOnce(&mut settings::ChatSettings),
    ) -> Result<(), String> {
        let _edit = self.settings_mutation.lock().await;
        let mut settings = self.feed.lock().await.settings.clone();
        let before = settings.clone();
        change(&mut settings);
        if settings == before {
            return Ok(());
        }
        self.settings_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save(&settings)?;
        self.feed.lock().await.settings = settings;
        Ok(())
    }
    /// Services of the enabled outputs. On-stream chat follows their platform rules even
    /// while the relay is stopped, so the overlay is right before the first frame airs.
    pub async fn set_stream_outputs(&self, outputs: Vec<&'static str>) {
        let mut feed = self.feed.lock().await;
        if feed.stream_outputs != outputs {
            feed.stream_outputs = outputs;
            feed.identity_revision = feed.identity_revision.wrapping_add(1);
        }
    }
    pub async fn set_settings(&self, settings: settings::ChatSettings) -> Result<(), String> {
        let edit = self.settings_mutation.lock().await;
        let mut settings = settings;
        // Only their own commands change these; a settings edit from an older copy keeps them.
        {
            let feed = self.feed.lock().await;
            settings.youtube_no_key = feed.settings.youtube_no_key;
            settings.on_stream_enabled = feed.settings.on_stream_enabled;
            settings.on_stream_port = feed.settings.on_stream_port;
            settings.name_style = feed.settings.name_style.clone();
            settings.bubble_look = feed.settings.bubble_look.clone();
            settings.dock_look = feed.settings.dock_look.clone();
            settings.viewers_show = feed.settings.viewers_show.clone();
            settings.disabled_sources = feed.settings.disabled_sources.clone();
        }
        let settings = settings.validate().map_err(str::to_owned)?;
        self.settings_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save(&settings)?;
        let reload = {
            let mut feed = self.feed.lock().await;
            let changed = feed.settings.emote_providers != settings.emote_providers;
            if feed.settings != settings {
                feed.identity_revision = feed.identity_revision.wrapping_add(1);
            }
            feed.settings = settings;
            if changed {
                feed.emote_ids
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, id)| id.clone().map(|id| (SOURCES[slot], id)))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        };
        drop(edit);
        for (source, id) in reload {
            start_emote_load(self.feed.clone(), source, id).await;
        }
        Ok(())
    }
    pub async fn emote_image(&self, key: &str) -> Option<String> {
        let (mime, bytes) = image_for(&self.feed, key).await?;
        use base64::Engine;
        Some(format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }
    fn remembered(&self) -> [Option<String>; 4] {
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .saved()
    }
    fn remember(&self, slot: usize, value: Option<String>) -> Result<(), &'static str> {
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set(slot, value)
    }
    async fn youtube_no_key(&self) -> bool {
        self.feed.lock().await.settings.youtube_no_key
    }
    /// Keyless inputs; encrypted credentials are loaded separately off-thread.
    async fn resumable(&self) -> Vec<Connect> {
        let saved = self.remembered();
        let mut slots = vec![0, 3];
        if self.youtube_no_key().await {
            slots.push(1);
        }
        slots
            .into_iter()
            .filter_map(|slot| {
                Some(Connect {
                    source: SOURCES[slot].into(),
                    channel: saved[slot].clone()?,
                    video: String::new(),
                    api_key: String::new(),
                    mode: if slot == 1 {
                        "no_key".into()
                    } else {
                        String::new()
                    },
                })
            })
            .collect()
    }
    async fn resume_inputs(&self) -> Vec<Connect> {
        let mut inputs = self.resumable().await;
        let saved = self.remembered();
        let disabled = self.feed.lock().await.settings.disabled_sources.clone();
        inputs.retain(|input| disabled.get(&input.source) != Some(&true));
        {
            let mut feed = self.feed.lock().await;
            for (slot, source) in SOURCES.iter().enumerate() {
                if disabled.get(*source) == Some(&true) && saved[slot].is_some() {
                    let provider = &mut feed.snapshot.providers[slot];
                    provider.channel = saved[slot].clone();
                    provider.state = "disabled";
                    provider.message = "Off".into();
                }
            }
        }
        if let Some(channel) = saved[2]
            .clone()
            .filter(|_| disabled.get("tiktok") != Some(&true))
        {
            let store = self.tiktok_key.clone();
            let loaded = tokio::task::spawn_blocking(move || store.load())
                .await
                .unwrap_or_else(|_| Err("Could not read the saved TikTok chat key.".into()));
            match loaded {
                Ok(Some(key)) => inputs.push(Connect {
                    source: "tiktok".into(),
                    channel,
                    video: String::new(),
                    api_key: key,
                    mode: String::new(),
                }),
                Ok(None) => {}
                Err(error) => {
                    let mut feed = self.feed.lock().await;
                    feed.snapshot.providers[2].channel = Some(channel);
                    feed.snapshot.providers[2].state = "error";
                    feed.snapshot.providers[2].message = error;
                }
            }
        }
        if saved[1].is_some() && !self.youtube_no_key().await {
            let keys = self.youtube_key.clone();
            let loaded = tokio::task::spawn_blocking(move || keys.load())
                .await
                .unwrap_or_else(|_| Err("Could not read the saved YouTube API key.".into()));
            match loaded {
                Ok(Some(_)) => {
                    self.feed.lock().await.snapshot.providers[1].has_session_key = true;
                    if disabled.get("youtube") != Some(&true) {
                        if let Ok(input) = self.reconnect_input("youtube").await {
                            inputs.push(input);
                        }
                    }
                }
                Ok(None) => {}
                Err(error) if disabled.get("youtube") != Some(&true) => {
                    let mut feed = self.feed.lock().await;
                    let provider = &mut feed.snapshot.providers[1];
                    provider.channel = saved[1].clone();
                    provider.state = "error";
                    provider.message = error;
                }
                Err(_) => {}
            }
        }
        inputs
    }
    /// Reconnects remembered chats when their secure credentials are available.
    pub async fn resume(&self) {
        let inputs = self.resume_inputs().await;
        futures_util::future::join_all(inputs.into_iter().map(|input| async move {
            let source = input.source.clone();
            if let Err(error) = self.connect(input).await {
                tracing::warn!(source, %error, "saved chat channel could not reconnect");
                if source == "tiktok" || source == "youtube" {
                    status(&self.feed, index(&source).unwrap(), "error", &error).await;
                }
            }
        }))
        .await;
    }
    pub fn write_waiting_page(&self, path: &std::path::Path) -> Result<(), String> {
        self.dock.write_waiting_page(path)
    }
    /// Release owned listeners and readers without changing the saved startup choices.
    pub async fn shutdown(&self) {
        let mut control = self.control.lock().await;
        for task in &mut control.tasks {
            if let Some(task) = task.take() {
                task.abort();
                let _ = task.await;
            }
        }
        if let Some(task) = control.server.take() {
            task.abort();
            let _ = task.await;
        }
        control.url = None;
        drop(control);
        self.dock.stop().await;
    }
    pub async fn start_dock(&self) -> Result<(), String> {
        self.dock.start(self.feed.clone()).await
    }
    pub async fn dock_info(&self) -> Result<dock::DockInfo, String> {
        self.dock.info().await
    }
    pub async fn dock_new_link(&self) -> Result<dock::DockInfo, String> {
        self.dock.rotate().await?;
        self.start_dock().await?;
        self.dock.info().await
    }
    pub async fn dock_look(&self, look: &str) -> Result<(), String> {
        self.dock.set_look(look).await?;
        self.save_owned(|s| s.dock_look = Some(look.into())).await
    }
    pub async fn viewers_show(&self, show: &str) -> Result<(), String> {
        if !["both", "total", "platforms"].contains(&show) {
            return Err("Choose what the viewers dock shows.".into());
        }
        self.save_owned(|s| s.viewers_show = Some(show.into()))
            .await
    }
    pub fn set_dock_delay_ms(&self, value: i64) {
        self.dock.set_delay_ms(value);
    }
    /// The chat or viewers dock's link and its OBS entry.
    async fn dock_entry(&self, viewers: bool) -> Result<(String, obs_dock::Entry), String> {
        let info = self.dock.info().await?;
        Ok(if viewers {
            (info.viewers_link, obs_dock::VIEWERS)
        } else {
            (info.link, obs_dock::CHAT)
        })
    }
    /// Whether OBS's settings hold this dock with the current link. Reads OBS's settings only;
    /// it may record the running OBS's path in `memory`.
    pub async fn dock_in_obs(
        &self,
        appdata: std::path::PathBuf,
        memory: std::path::PathBuf,
        viewers: bool,
    ) -> Result<&'static str, String> {
        let (url, entry) = self.dock_entry(viewers).await?;
        tokio::task::spawn_blocking(move || {
            let (_, obs_exe) = observe_obs(&memory);
            let root = obs_dock::settings_root(&appdata, obs_exe.as_deref());
            Ok(match obs_dock::presence(&root, &url, entry)? {
                obs_dock::Presence::Current => "current",
                obs_dock::Presence::Outdated => "outdated",
                obs_dock::Presence::Missing => "missing",
            })
        })
        .await
        .map_err(|_| "Could not read OBS settings.")?
    }
    /// `appdata` is the Roaming folder; OBS may have moved its settings from there, or be a
    /// portable OBS that keeps them beside itself (found through `memory`).
    pub async fn dock_add_to_obs(
        &self,
        appdata: std::path::PathBuf,
        memory: std::path::PathBuf,
        viewers: bool,
    ) -> Result<&'static str, String> {
        let (url, entry) = self.dock_entry(viewers).await?;
        tokio::task::spawn_blocking(move || {
            obs_dock::add_to_observed_install(&appdata, &url, entry, || observe_obs(&memory))
                .map(add_result)
        })
        .await
        .map_err(|_| "Could not update OBS settings.")?
    }
    #[cfg(test)]
    pub async fn snapshot(&self) -> Snapshot {
        self.feed.lock().await.snapshot.clone()
    }
    pub async fn updates(&self, after: Option<u64>, messages: bool, surface: &str) -> Update {
        let (overlay_enabled, overlay_error) = {
            let control = self.control.lock().await;
            (control.url.is_some(), control.overlay_error)
        };
        let mut update =
            self.feed
                .lock()
                .await
                .update(after, if messages { LIMIT } else { 0 }, surface);
        update.overlay_enabled = overlay_enabled;
        update.overlay_error = overlay_error;
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        channels.retry();
        update.remembered = channels.saved();
        update.channel_error = channels.error();
        update
    }
    pub async fn presentation(&self, name_style: &str, bubble_look: &str) -> Result<(), String> {
        let name_style = match name_style {
            "platform" => "platform",
            "original" => "original",
            _ => return Err("Choose App colours or Original names.".into()),
        };
        let bubble_look = match bubble_look {
            "dark" => "dark",
            "light" => "light",
            _ => return Err("Choose Dark or Light chat bubbles.".into()),
        };
        {
            let mut feed = self.feed.lock().await;
            feed.name_style = name_style;
            feed.bubble_look = bubble_look;
        }
        self.save_owned(|s| {
            s.name_style = Some(name_style.into());
            s.bubble_look = Some(bubble_look.into());
        })
        .await
    }
    pub async fn connect(&self, input: Connect) -> Result<(), String> {
        let auth = self.twitch_auth.clone();
        let channels = self.channels.clone();
        let broadcasting = self.broadcasting.clone();
        self.connect_using(input, move |slot, feed, input| async move {
            match slot {
                0 => {
                    tokio::select! {
                        result = run_reader(&feed, 0, || twitch_at(&feed, &input.channel, "wss://irc-ws.chat.twitch.tv:443")) => result,
                        _ = refresh_twitch_loop(&feed, &input.channel, &auth) => unreachable!(),
                        _ = twitch_viewers_loop(&feed, &input.channel) => unreachable!(),
                    }
                },
                1 => {
                    let handle_schedule = Mutex::new(HandleSchedule::new());
                    let read = run_reader(&feed, 1, || async {
                        if input.mode == "no_key" {
                            youtube_web::run(&feed, &input).await
                        } else {
                            youtube(
                                &feed,
                                &input,
                                channels.clone(),
                                broadcasting.clone(),
                                &handle_schedule,
                            )
                            .await
                        }
                    });
                    tokio::select! {
                        result = read => result,
                        _ = youtube_web::viewers_loop(&feed) => unreachable!(),
                    }
                }
                2 => tiktok::run(&feed, &input, &broadcasting).await,
                _ => {
                    let channel = input.channel.to_ascii_lowercase();
                    tokio::select! {
                        result = kick::run(&feed, &channel) => result,
                        _ = kick::viewers_loop(&feed, &channel) => unreachable!(),
                    }
                }
            }
        })
        .await
    }
    /// The output states arrive every health tick; Mora's chat readers never change them.
    pub async fn set_air(&self, air: Air) {
        self.feed.lock().await.air = air;
    }
    pub fn set_broadcasting(&self, value: bool) {
        let previous = self
            .broadcasting
            .swap(value, std::sync::atomic::Ordering::Relaxed);
        if value && !previous {
            self.broadcast_starts
                .send_modify(|generation| *generation = generation.wrapping_add(1));
        }
    }
    pub async fn begin_summary(&self) {
        let mut feed = self.feed.lock().await;
        let providers = feed.snapshot.providers.clone();
        feed.summary.begin(&providers, &self.remembered());
        if providers[2].state != "connected" {
            feed.summary.summary.tiktok_last_issue = feed.tiktok_last_issue.map(str::to_owned);
        }
    }
    pub async fn sample_summary_viewers(&self) {
        let feed = &mut *self.feed.lock().await;
        let viewers = feed.shown_viewers();
        feed.summary.viewers(&viewers, &feed.stream_outputs);
    }
    pub async fn end_summary(&self) -> ChatSummary {
        self.feed.lock().await.summary.end()
    }
    pub async fn twitch_status(&self) -> twitch_auth::View {
        self.twitch_auth.status().await
    }
    pub async fn twitch_start(&self) -> Result<twitch_auth::View, String> {
        self.twitch_auth.start().await
    }
    pub async fn twitch_poll(&self) -> Result<twitch_auth::View, String> {
        let view = self.twitch_auth.poll().await?;
        if view.state == "signed_in" {
            let channel = self.feed.lock().await.snapshot.providers[0].channel.clone();
            if let Some(channel) = channel {
                refresh_twitch_art(&self.feed, &channel, &self.twitch_auth).await;
            }
        }
        Ok(view)
    }
    pub async fn twitch_cancel(&self) -> twitch_auth::View {
        self.twitch_auth.cancel().await
    }
    pub async fn twitch_sign_out(&self) -> Result<twitch_auth::View, String> {
        let view = self.twitch_auth.sign_out().await?;
        let mut feed = self.feed.lock().await;
        feed.twitch_art.clear();
        feed.emotes.replace_badges(Default::default());
        feed.twitch_badge_status.clear();
        feed.identity_revision = feed.identity_revision.wrapping_add(1);
        for entry in &mut feed.snapshot.messages {
            if entry.source == "twitch" {
                for badge in &mut entry.badges {
                    badge.image = None;
                    badge.title = None;
                }
            }
        }
        Ok(view)
    }
    pub async fn secrets(&self) -> Vec<String> {
        let mut secrets = self.twitch_auth.secrets().await;
        // Include dormant credentials too: off/public-mode chats still retain their keys.
        for keys in [self.youtube_key.clone(), self.tiktok_key.clone()] {
            if let Ok(Ok(Some(key))) = tokio::task::spawn_blocking(move || keys.load()).await {
                secrets.push(key);
            }
        }
        secrets.extend(self.control.lock().await.keys.iter().flatten().cloned());
        if let Some(token) = self.dock.token().await {
            secrets.push(token);
        }
        let control = self.control.lock().await;
        if let Some(token) = control
            .url
            .as_deref()
            .and_then(|url| url.split_once("?token=").map(|(_, token)| token))
        {
            secrets.push(scoped_overlay_token(token));
            secrets.push(token.to_owned());
        }
        secrets
    }
    async fn connect_using<R, F>(&self, mut input: Connect, reader: R) -> Result<(), String>
    where
        R: FnOnce(usize, Arc<Mutex<Feed>>, Connect) -> F + Send + 'static,
        F: std::future::Future<Output = Result<(), &'static str>> + Send,
    {
        let slot = index(&input.source)?;
        input::normalize(&mut input)?;
        let save_tiktok_key = slot == 2 && !input.api_key.is_empty();
        let save_youtube_key = slot == 1 && input.mode != "no_key" && !input.api_key.is_empty();
        let mut control = self.control.lock().await;
        if slot == 1 && input.api_key.is_empty() && input.mode != "no_key" {
            let keys = self.youtube_key.clone();
            input.api_key = tokio::task::spawn_blocking(move || keys.load())
                .await
                .map_err(|_| "Could not read the saved YouTube API key.")??
                .unwrap_or_default();
        }
        // The store, not memory: a rejected replacement has already been withdrawn there.
        if slot == 2 && input.api_key.is_empty() {
            let store = self.tiktok_key.clone();
            input.api_key = tokio::task::spawn_blocking(move || store.load())
                .await
                .map_err(|_| "Could not read the saved TikTok chat key.")??
                .unwrap_or_default();
        }
        if slot == 0
            && (input.channel.is_empty()
                || input.channel.len() > 25
                || !input
                    .channel
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            return Err("Enter a Twitch channel name or channel link.".into());
        }
        if slot == 1 {
            if !matches!(input.mode.as_str(), "" | "key" | "no_key") {
                return Err("Choose a YouTube chat mode.".into());
            }
            if input.video.is_empty() && input.channel.is_empty() {
                return Err("Enter a YouTube @handle or current live-video link.".into());
            }
            if input.mode != "no_key"
                && (input.api_key.len() < 20
                    || input.api_key.len() > 256
                    || !input
                        .api_key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
            {
                return Err("Enter a valid YouTube Data API key.".into());
            }
            if input.channel.trim_start_matches('@').chars().count() > 100
                || input.channel.chars().any(char::is_control)
            {
                return Err("Enter a valid channel handle.".into());
            }
            if !input.video.is_empty()
                && (input.video.len() != 11
                    || !input
                        .video
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
            {
                return Err("Use a YouTube live-video link or its 11-character ID.".into());
            }
        }
        if slot == 2 {
            tiktok::validate(&input)?;
        }
        if slot == 3 {
            kick::validate(&input.channel)?;
        }
        let mut undo = None;
        if save_tiktok_key || save_youtube_key {
            let keys = if save_youtube_key {
                self.youtube_key.clone()
            } else {
                self.tiktok_key.clone()
            };
            let key = input.api_key.clone();
            undo = tokio::task::spawn_blocking(move || keys.replace(&key))
                .await
                .map_err(|_| {
                    if save_youtube_key {
                        "Could not save the YouTube API key securely."
                    } else {
                        "Could not save the TikTok chat key securely."
                    }
                })??;
        }
        let saved_mode = self
            .save_owned(|settings| {
                settings.disabled_sources.remove(&input.source);
                if slot == 1 {
                    settings.youtube_no_key = input.mode == "no_key";
                }
            })
            .await;
        if let Err(error) = saved_mode {
            if let Some(undo) = undo {
                let _ = tokio::task::spawn_blocking(move || undo.run()).await;
            }
            return Err(error);
        }
        if let Some(task) = control.tasks[slot].take() {
            task.abort();
            let _ = task.await;
        }
        let saved = {
            let mut feed = self.feed.lock().await;
            // Older profiles use a bare eleven-byte value for a keyed video.
            // Retain the handle marker on disk when a channel would look identical.
            let channel = if slot == 1
                && input.mode != "no_key"
                && input.video.is_empty()
                && input.channel.len() == 11
            {
                format!("@{}", input.channel)
            } else if input.video.is_empty() {
                input.channel.clone()
            } else if input.mode == "no_key" {
                format!("https://youtu.be/{}", input.video)
            } else {
                input.video.clone()
            };
            let resuming = feed.snapshot.providers[slot].state == "disabled"
                && self.remembered()[slot].as_deref() == Some(channel.as_str());
            if !resuming {
                feed.clear_source(&input.source);
            }
            if slot == 2 {
                feed.tiktok_last_issue = None;
            }
            if slot == 1 {
                feed.youtube_follow_channel = input.video.is_empty();
            }
            feed.snapshot.providers[slot] = Provider::idle(SOURCES[slot]);
            feed.viewers[slot] = Viewers::default();
            if slot == 1 {
                feed.youtube_video = None;
            }
            let provider = &mut feed.snapshot.providers[slot];
            // Canonical video links keep keyless video IDs distinct from bare handles.
            provider.channel = Some(channel);
            provider.has_session_key = slot == 2 || (slot == 1 && input.mode != "no_key");
            self.remember(slot, provider.channel.clone())
        };
        control.keys[slot] = if slot == 2 || (slot == 1 && input.mode != "no_key") {
            Some(input.api_key.clone())
        } else {
            None
        };
        status(&self.feed, slot, "connecting", "Connecting…").await;
        let feed = self.feed.clone();
        control.tasks[slot] = Some(tokio::spawn(async move {
            let result = reader(slot, feed.clone(), input).await;
            if let Err(message) = result {
                // Withdraw only a specifically rejected credential, not an access/quota failure.
                if let Some(undo) = undo.filter(|_| {
                    (slot == 2 && message == tiktok::KEY_REJECTED)
                        || (slot == 1 && message == YOUTUBE_KEY_REJECTED)
                }) {
                    let kept = tokio::task::spawn_blocking(move || undo.run())
                        .await
                        .unwrap_or(true);
                    feed.lock().await.snapshot.providers[slot].has_session_key = kept;
                }
                status(&feed, slot, "error", message).await;
            }
        }));
        saved.map_err(str::to_owned)
    }
    async fn reconnect_input(&self, source: &str) -> Result<Connect, String> {
        let slot = index(source)?;
        let channel = self.remembered()[slot]
            .clone()
            .ok_or("Add a chat in Mora under Chat.")?;
        let no_key = slot == 1 && self.youtube_no_key().await;
        let video = slot == 1 && !no_key && channel.len() == 11 && !channel.starts_with('@');
        Ok(Connect {
            source: source.into(),
            channel: if video {
                String::new()
            } else {
                channel.clone()
            },
            video: if video { channel } else { String::new() },
            api_key: String::new(),
            mode: if no_key {
                "no_key".into()
            } else {
                String::new()
            },
        })
    }
    pub async fn set_enabled(&self, source: &str, enabled: bool) -> Result<(), String> {
        let slot = index(source)?;
        if enabled {
            return self.connect(self.reconnect_input(source).await?).await;
        }
        let mut control = self.control.lock().await;
        let channel = self.remembered()[slot]
            .clone()
            .ok_or("Add a chat in Mora under Chat.")?;
        // Refuse an unsaved off transition before touching the working connection or key.
        self.save_owned(|settings| {
            settings.disabled_sources.insert(source.into(), true);
        })
        .await?;
        if let Some(task) = control.tasks[slot].take() {
            task.abort();
            let _ = task.await;
        }
        {
            let mut feed = self.feed.lock().await;
            feed.snapshot.providers[slot].channel.get_or_insert(channel);
        }
        status(&self.feed, slot, "disabled", "Off").await;
        Ok(())
    }
    pub async fn disconnect(&self, source: &str) -> Result<(), String> {
        let slot = index(source)?;
        let mut control = self.control.lock().await;
        if slot == 1 || slot == 2 {
            let keys = if slot == 1 {
                self.youtube_key.clone()
            } else {
                self.tiktok_key.clone()
            };
            tokio::task::spawn_blocking(move || keys.remove())
                .await
                .map_err(|_| {
                    if slot == 1 {
                        "Could not remove the saved YouTube API key."
                    } else {
                        "Could not remove the saved TikTok chat key."
                    }
                })??;
        }
        if let Some(task) = control.tasks[slot].take() {
            task.abort();
            let _ = task.await;
        }
        control.keys[slot] = None;
        if slot == 1 {
            if let Err(error) = self
                .save_owned(|settings| settings.youtube_no_key = false)
                .await
            {
                tracing::warn!(%error,"could not persist YouTube chat mode on removal");
            }
        }
        let saved = self.remember(slot, None);
        let mut feed = self.feed.lock().await;
        feed.clear_source(source);
        if slot == 2 {
            feed.tiktok_last_issue = None;
        }
        feed.snapshot.providers[slot] = Provider::idle(SOURCES[slot]);
        feed.viewers[slot] = Viewers::default();
        if slot == 1 {
            feed.youtube_video = None;
        }
        feed.summary.connection(slot, "disconnected");
        saved.map_err(str::to_owned)
    }
    #[cfg(test)]
    async fn overlay(&self, enabled: bool) -> Result<Option<String>, String> {
        self.overlay_link(enabled, None).await
    }

    /// The settings commit and listener change share one serialized transition.
    pub async fn overlay_link(
        &self,
        enabled: bool,
        scope: Option<&str>,
    ) -> Result<Option<String>, String> {
        let tiktok = match scope {
            Some("tiktok") => true,
            None => false,
            _ => return Err("Choose a supported chat overlay.".into()),
        };
        let mut control = self.control.lock().await;
        if !enabled {
            // Leave the existing listener active if the off request cannot be saved.
            self.save_owned(|settings| settings.on_stream_enabled = false)
                .await
                .map_err(|_| {
                    if control.url.is_some() {
                        "Chat is still on stream. Mora could not save the change.".to_owned()
                    } else {
                        "Could not save the chat overlay settings.".to_owned()
                    }
                })?;
            if let Some(task) = control.server.take() {
                task.abort();
                let _ = task.await;
            }
            control.url = None;
            control.overlay_error = None;
            return Ok(None);
        }
        if control.url.is_none() {
            let result = self.start_overlay(&mut control).await;
            control.overlay_error = result.as_ref().err().copied();
            result?;
        }
        if tiktok {
            let (url, token) = control
                .url
                .as_ref()
                .unwrap()
                .split_once("/?token=")
                .unwrap();
            Ok(Some(format!(
                "{url}/tiktok/?token={}",
                scoped_overlay_token(token)
            )))
        } else {
            Ok(control.url.clone())
        }
    }

    pub async fn restore_overlay(&self) {
        if self.feed.lock().await.settings.on_stream_enabled {
            if let Err(error) = self.overlay_link(true, None).await {
                tracing::warn!(%error, "chat on stream could not be restored");
            }
        }
    }

    fn overlay_token(&self) -> Result<String, String> {
        if let Some(token) = self.overlay_store.load()? {
            if token.starts_with("ss-")
                && token.len() == 35
                && token[3..].bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Ok(token);
            }
            return Err("Could not read the saved chat overlay key.".into());
        }
        let token = streamshift_relay::gen_publish_token();
        self.overlay_store.save(&token)?;
        Ok(token)
    }

    async fn start_overlay(&self, control: &mut Control) -> Result<(), &'static str> {
        let token = self
            .overlay_token()
            .map_err(|_| "Could not read the saved chat overlay key.")?;
        let saved_port = self.feed.lock().await.settings.on_stream_port;
        let mut listener = None;
        for &port in &self.overlay_ports {
            if port != 0 && saved_port.is_some_and(|saved| saved != port) {
                continue;
            }
            if let Ok(bound) =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await
            {
                listener = Some(bound);
                break;
            }
        }
        let listener = listener.ok_or(
            "The saved chat overlay port is unavailable. Free it and turn chat on stream on again.",
        )?;
        let port = listener
            .local_addr()
            .map_err(|_| "Could not read the overlay port.")?
            .port();
        // Persist before serving: a settings failure never exposes an enabled browser source.
        self.save_owned(|settings| {
            settings.on_stream_enabled = true;
            settings.on_stream_port = Some(port);
        })
        .await
        .map_err(|_| "Could not save the chat overlay settings.")?;

        let root = Arc::new(Web {
            language: self.language,
            token: token.clone(),
            feed: self.feed.clone(),
            tiktok: false,
        });
        let tiktok = Arc::new(Web {
            language: self.language,
            token: scoped_overlay_token(&token),
            feed: self.feed.clone(),
            tiktok: true,
        });
        let app = viewer_routes(root)
            .merge(
                axum::Router::new()
                    .route("/tiktok/", axum::routing::get(page))
                    .route("/tiktok/state", axum::routing::get(web_state))
                    .route("/tiktok/e/{key}", axum::routing::get(web_emote))
                    .with_state(tiktok),
            )
            .fallback(crate::loopback::not_found);
        control.server = Some(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        control.url = Some(format!("http://127.0.0.1:{port}/?token={token}"));
        Ok(())
    }
}
async fn image_for(feed: &Mutex<Feed>, key: &str) -> Option<(&'static str, Vec<u8>)> {
    let client = feed.lock().await.emotes.image_client()?;
    image_for_with(feed, key, |url| emotes::fetch_image_with(&client, url)).await
}
async fn image_for_with<F, Fut>(
    feed: &Mutex<Feed>,
    key: &str,
    fetch_image: F,
) -> Option<(&'static str, Vec<u8>)>
where
    F: FnOnce(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Option<(&'static str, Vec<u8>)>>,
{
    if !emotes::valid_key(key) {
        return None;
    }
    let fetch = {
        let mut feed = feed.lock().await;
        feed.emotes.begin_fetch(key)?
    };
    match fetch {
        emotes::Fetch::Wait(mut finished) => {
            tokio::time::timeout(emotes::GIF_WAIT, finished.changed())
                .await
                .ok()?
                .ok()?;
            finished.borrow().clone().flatten()
        }
        emotes::Fetch::Start(request) => {
            let image = request.fetch(fetch_image).await;
            request.complete(image.clone());
            drop(request);
            feed.lock().await.emotes.image_result(key, image.is_some());
            image
        }
    }
}
fn index(source: &str) -> Result<usize, String> {
    match source {
        "twitch" => Ok(0),
        "youtube" => Ok(1),
        "tiktok" => Ok(2),
        "kick" => Ok(3),
        _ => Err("Choose Twitch, YouTube, TikTok or Kick.".into()),
    }
}
fn clean(s: &str, cap: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(cap).collect()
}
async fn status(feed: &Mutex<Feed>, slot: usize, state: &'static str, message: impl Into<String>) {
    feed.lock().await.set_status(slot, state, message);
}

/// An emote provider that could not be reached is asked again after 1, 2, 4, 8 and 16 minutes.
const EMOTE_RETRY: Duration = Duration::from_secs(60);
const EMOTE_ATTEMPTS: u32 = 6;
async fn start_emote_load(feed: Arc<Mutex<Feed>>, source: &'static str, id: String) {
    let Ok(slot) = index(source) else { return };
    if id.is_empty() || id.len() > 40 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }
    let (generation, enabled) = {
        let mut feed = feed.lock().await;
        feed.emote_generation[slot] = feed.emote_generation[slot].wrapping_add(1);
        feed.emote_ids[slot] = Some(id.clone());
        feed.emotes.forget_status(source);
        (
            feed.emote_generation[slot],
            feed.settings.emote_providers.clone(),
        )
    };
    // The emotes already loaded stay until their replacements arrive, and a provider that could
    // not be reached is asked again while this chat is still the one being read.
    tokio::spawn(async move {
        let mut wanted = enabled;
        for attempt in 0..EMOTE_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(EMOTE_RETRY * (1 << (attempt - 1))).await;
                if feed.lock().await.emote_generation[slot] != generation {
                    return;
                }
            }
            let (emotes, mut status) = emotes::load(source, &id, &wanted).await;
            if attempt > 0 {
                // Only the providers asked again; the others keep what they reported.
                status.retain(|provider, _| wanted.get(provider) == Some(&true));
            }
            let missing = emotes::unreachable(&status);
            let mut feed = feed.lock().await;
            if feed.emote_generation[slot] != generation {
                return;
            }
            feed.emotes.replace_providers(source, emotes, status);
            feed.refresh_parts(source);
            if missing.is_empty() {
                return;
            }
            wanted = emotes::PROVIDERS
                .map(|provider| {
                    (
                        provider.to_owned(),
                        missing.iter().any(|name| name == provider),
                    )
                })
                .into();
        }
    });
}

// IRC metadata is untrusted plain text. Moderation removes previously displayed messages.
fn irc_command(line: &str) -> &str {
    let rest = if line.starts_with('@') {
        line.split_once(' ').map_or("", |(_, rest)| rest)
    } else {
        line
    };
    let rest = if rest.starts_with(':') {
        rest.split_once(' ').map_or("", |(_, rest)| rest)
    } else {
        rest
    };
    rest
}
fn irc_unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some(':') => out.push(';'),
            // Line breaks inside a tag have no place in one chat line.
            Some('r' | 'n') | None => {}
            Some(other) => out.push(other),
        }
    }
    out
}
/// The name Twitch shows; an account that never set one is shown by its login.
fn twitch_name(display: &str, login: &str) -> String {
    let name = irc_unescape(display);
    if name.trim().is_empty() {
        login.to_owned()
    } else {
        name
    }
}
fn irc_line(feed: &mut Feed, line: &str, channel: &str) -> bool {
    let (tags, rest) = if let Some(tagged) = line.strip_prefix('@') {
        tagged.split_once(' ').unwrap_or(("", line))
    } else {
        ("", line)
    };
    let tag = |name: &str| {
        tags.split(';')
            .find_map(|t| {
                t.split_once('=')
                    .filter(|(k, _)| *k == name)
                    .map(|(_, v)| v)
            })
            .unwrap_or("")
    };
    let login = rest
        .strip_prefix(':')
        .and_then(|r| r.split_once('!'))
        .map(|(login, _)| login)
        .unwrap_or("");
    let rest = rest
        .strip_prefix(':')
        .and_then(|r| r.split_once(' '))
        .map_or(rest, |(_, r)| r);
    let (header, body) = rest.split_once(" :").unwrap_or((rest, ""));
    let mut words = header.split_whitespace();
    let command = words.next().unwrap_or("");
    if words.next() != Some(format!("#{channel}").as_str()) {
        return false;
    }
    match command {
        "PRIVMSG" => {
            let action = body
                .strip_prefix("\u{1}ACTION ")
                .and_then(|s| s.strip_suffix('\u{1}'));
            let message = action.unwrap_or(body);
            let id = tag("id");
            feed.push_identity(
                "twitch",
                id,
                tag("user-id"),
                &twitch_name(tag("display-name"), login),
                message,
                (
                    identity::colour(tag("color")),
                    identity::twitch(tag("badges"), tag("badge-info")),
                ),
            );
            feed.decorate("twitch", id, |entry| {
                if !login.is_empty() {
                    entry.login = clean(login, 80).to_lowercase();
                }
                entry.action = action.is_some();
                entry.first_message = tag("first-msg") == "1";
                if !tag("bits").is_empty() {
                    entry.kind = "bits";
                    let mut event = ChatEvent::new("bits", "bits");
                    event.count = tag("bits").parse().ok();
                    entry.event = Some(event);
                }
                if !tag("reply-parent-display-name").is_empty() {
                    entry.reply = Some(ChatReply {
                        author: clean(&irc_unescape(tag("reply-parent-display-name")), 80),
                        excerpt: clean(&irc_unescape(tag("reply-parent-msg-body")), 160),
                    });
                }
            });
            let parts = parts::twitch_message(message, tag("emotes"), &irc_unescape(tag("gifs")));
            feed.rich_parts("twitch", id, parts);
        }
        "USERNOTICE" => {
            let message_id = tag("msg-id");
            let batch = tag("msg-param-community-gift-id");
            if message_id == "subgift"
                && !batch.is_empty()
                && feed.gift_batches.iter().any(|v| v == batch)
            {
                return false;
            }
            let (kind, code) = match message_id {
                "sub" => ("sub", "sub"),
                "resub" => ("sub", "resub"),
                "subgift" => ("gift", "subgift"),
                "submysterygift" => ("gift", "submysterygift"),
                "raid" => ("raid", "raid"),
                "announcement" => ("announce", "announcement"),
                "viewermilestone" if tag("msg-param-category") == "watch-streak" => {
                    ("announce", "watchstreak")
                }
                "viewermilestone" => ("announce", "viewermilestone"),
                "giftpaidupgrade" => ("sub", "giftupgrade"),
                "primepaidupgrade" => ("sub", "primeupgrade"),
                "bitsbadgetier" => ("bits", "bitsbadgetier"),
                _ => {
                    feed.skip_malformed(0);
                    return false;
                }
            };
            if message_id == "submysterygift" && !batch.is_empty() {
                feed.gift_batches.push_back(batch.to_owned());
                while feed.gift_batches.len() > 20 {
                    feed.gift_batches.pop_front();
                }
            }
            let id = tag("id");
            let author = if message_id == "raid" {
                twitch_name(tag("msg-param-displayName"), tag("msg-param-login"))
            } else {
                twitch_name(tag("display-name"), tag("login"))
            };
            let text = if body.is_empty() {
                irc_unescape(tag("system-msg"))
            } else {
                body.into()
            };
            feed.push_identity(
                "twitch",
                id,
                tag("user-id"),
                &author,
                &text,
                (
                    identity::colour(tag("color")),
                    identity::twitch(tag("badges"), tag("badge-info")),
                ),
            );
            feed.decorate("twitch", id, |entry| {
                if !tag("login").is_empty() {
                    entry.login = clean(tag("login"), 80).to_lowercase();
                }
                entry.kind = kind;
                let mut event = ChatEvent::new(kind, code);
                if code == "viewermilestone" {
                    event.amount = Some(clean(&irc_unescape(tag("msg-param-value")), 40));
                }
                event.months = tag("msg-param-cumulative-months")
                    .parse()
                    .ok()
                    .or_else(|| tag("msg-param-gift-months").parse().ok());
                // A watch streak's length and a Bits badge's tier are counts the label words.
                let counted = match code {
                    "watchstreak" => "msg-param-value",
                    "bitsbadgetier" => "msg-param-threshold",
                    "raid" => "msg-param-viewerCount",
                    _ => "msg-param-mass-gift-count",
                };
                event.count = tag(counted).parse().ok();
                event.tier = match tag("msg-param-sub-plan") {
                    "Prime" => Some("Prime".into()),
                    "1000" => Some("Tier 1".into()),
                    "2000" => Some("Tier 2".into()),
                    "3000" => Some("Tier 3".into()),
                    _ => None,
                };
                if !tag("msg-param-recipient-display-name").is_empty() {
                    event.recipient = Some(clean(
                        &irc_unescape(tag("msg-param-recipient-display-name")),
                        80,
                    ));
                }
                entry.event = Some(event);
            });
            feed.rich_parts("twitch", id, parts::twitch(&text, tag("emotes")));
        }
        "CLEARMSG" => feed
            .snapshot
            .messages
            .retain(|m| m.source != "twitch" || m.id != tag("target-msg-id")),
        "CLEARCHAT" => {
            if !tag("target-user-id").is_empty() {
                feed.remove_author("twitch", tag("target-user-id"));
            } else if body.is_empty() {
                // Keep deduplication history: replayed messages must not undo moderation.
                feed.snapshot.messages.retain(|m| m.source != "twitch");
            }
        }
        "ROOMSTATE" => return true,
        _ => {}
    }
    false
}
/// Puts the current badge art on the messages already shown. The docks redraw every row when
/// `identity_revision` moves, so it moves only when a badge really changed.
fn apply_twitch_art(feed: &mut Feed) {
    let mut changed = false;
    for entry in &mut feed.snapshot.messages {
        if entry.source != "twitch" {
            continue;
        }
        for badge in &mut entry.badges {
            let art = badge
                .set_id
                .as_ref()
                .zip(badge.version.as_ref())
                .and_then(|(set, version)| feed.twitch_art.get(&(set.clone(), version.clone())));
            let (image, title) = art
                .map(|art| (art.image.clone(), art.title.clone()))
                .unzip();
            if badge.image != image || badge.title != title {
                changed = true;
                badge.image = image;
                badge.title = title;
            }
        }
    }
    if changed {
        feed.identity_revision = feed.identity_revision.wrapping_add(1);
    }
}
async fn refresh_twitch_art(
    feed: &Arc<Mutex<Feed>>,
    channel: &str,
    auth: &twitch_auth::TwitchAuth,
) -> bool {
    let generation = auth.generation();
    let sign_in_generation = auth.sign_in_generation();
    let token = auth.access().await;
    let channel_generation = {
        let mut feed = feed.lock().await;
        if feed.snapshot.providers[0].channel.as_deref() != Some(channel)
            || auth.generation() != generation
        {
            return false;
        }
        feed.begin_badge_refresh(sign_in_generation);
        feed.emote_generation[0]
    };
    let definitions = if let Some(token) = token.as_deref() {
        tokio::time::timeout(
            Duration::from_secs(60),
            twitch_badges::fetch(channel, auth.client_id(), token),
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let mut feed = feed.lock().await;
    if feed.snapshot.providers[0].channel.as_deref() != Some(channel)
        || auth.generation() != generation
        || feed.emote_generation[0] != channel_generation
    {
        return false;
    }
    let success = definitions.is_some();
    if let Some(definitions) = definitions {
        feed.twitch_art = feed.emotes.replace_badges(definitions);
    }
    feed.twitch_badge_status = if token.is_some() && !success {
        "Badge definitions couldn't load · retrying".into()
    } else {
        String::new()
    };
    apply_twitch_art(&mut feed);
    success
}
async fn refresh_twitch_loop(
    feed: &Arc<Mutex<Feed>>,
    channel: &str,
    auth: &twitch_auth::TwitchAuth,
) {
    let mut generation = u64::MAX;
    let mut due = tokio::time::Instant::now();
    loop {
        // access() refreshes expiring credentials; a changed generation refreshes art too.
        let has_access = auth.access().await.is_some();
        let connected = feed.lock().await.snapshot.providers[0].state == "connected";
        if auth.generation() != generation
            || (connected && has_access && tokio::time::Instant::now() >= due)
        {
            let success = refresh_twitch_art(feed, channel, auth).await;
            generation = auth.generation();
            due =
                tokio::time::Instant::now() + Duration::from_secs(if success { 3600 } else { 15 });
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

/// Twitch's own website reads a channel's live viewers without signing in, through its GraphQL
/// endpoint and public web client ID. It is not
/// a documented API: a failed read keeps the last count for a while. Read once a minute while
/// the chat is connected.
const TWITCH_WEB_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
async fn twitch_viewers_loop(feed: &Mutex<Feed>, channel: &str) {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build();
    let Ok(http) = http else {
        return std::future::pending().await;
    };
    let login = channel.trim_start_matches('#').to_ascii_lowercase();
    let query = serde_json::json!({
        "query": "query($login:String!){user(login:$login){stream{viewersCount}}}",
        "variables": {"login": login},
    });
    loop {
        if feed.lock().await.snapshot.providers[0].state != "connected" {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let read = async {
            let mut response = http
                .post("https://gql.twitch.tv/gql")
                .header("Client-Id", TWITCH_WEB_CLIENT_ID)
                .json(&query)
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if body.len() + chunk.len() > MAX_BODY {
                    return None;
                }
                body.extend_from_slice(&chunk);
            }
            twitch_web_viewers(&serde_json::from_slice(&body).ok()?)
        };
        let read = read.await;
        {
            let mut feed = feed.lock().await;
            if feed.snapshot.providers[0].state == "connected" {
                match read {
                    Some((live, count)) => feed.set_viewers(0, live, count),
                    None => feed.viewers_failed(0),
                }
            }
        }
        next_viewers_read(feed, 0, 60).await;
    }
}
/// Waits for the next read, or until the chat drops: a reader then reads again as soon as the
/// chat is back, not up to a minute later. Off air a count is only kept from going stale.
async fn next_viewers_read(feed: &Mutex<Feed>, slot: usize, seconds: u64) {
    next_read(feed, seconds, VIEWERS_FRESH.as_secs() - 20, |feed| {
        feed.snapshot.providers[slot].state == "connected"
    })
    .await;
}
/// Waits between reads of a public page: `on_air` seconds while an output streams, `off_air`
/// otherwise. Going on air ends a long wait early; so does `keep` turning false.
async fn next_read(feed: &Mutex<Feed>, on_air: u64, off_air: u64, keep: impl Fn(&Feed) -> bool) {
    let started = tokio::time::Instant::now();
    loop {
        {
            let feed = feed.lock().await;
            let wait = if feed.on_air() { on_air } else { off_air };
            if !keep(&feed) || started.elapsed() >= Duration::from_secs(wait) {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
/// The website's answer: a live stream with its viewers, a channel off air (`stream` null), or
/// nothing usable (an error or an unknown channel), which keeps the last count.
fn twitch_web_viewers(value: &Value) -> Option<(bool, Option<u64>)> {
    let user = value["data"]["user"].as_object()?;
    match user.get("stream")? {
        Value::Null => Some((false, None)),
        stream => Some((true, number(&stream["viewersCount"]))),
    }
}

async fn twitch_api(
    http: &reqwest::Client,
    url: &str,
    client_id: &str,
    token: &str,
) -> Option<Value> {
    let mut response = http
        .get(url)
        .header("Client-Id", client_id)
        .bearer_auth(token)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

async fn twitch_at(
    feed: &Arc<Mutex<Feed>>,
    channel: &str,
    endpoint: &str,
) -> Result<(), ReaderFailure> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(64 * 1024))
        .max_frame_size(Some(64 * 1024));
    let (socket, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_with_config(endpoint, Some(config), false),
    )
    .await
    .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?
    .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?;
    twitch_session(socket, feed, channel).await
}
async fn twitch_session<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut socket: tokio_tungstenite::WebSocketStream<S>,
    feed: &Arc<Mutex<Feed>>,
    channel: &str,
) -> Result<(), ReaderFailure> {
    let nick = format!(
        "justinfan{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    // Anonymous IRC still needs the protocol password command. This fixed placeholder is
    // not an account credential. Twitch expects one IRC command per WebSocket message.
    for command in [
        "CAP REQ :twitch.tv/tags twitch.tv/commands".into(),
        "PASS SCHMOOPIIE".into(),
        format!("NICK {nick}"),
        format!("JOIN #{channel}"),
    ] {
        tokio::time::timeout(
            Duration::from_secs(10),
            socket.send(Message::Text(format!("{command}\r\n").into())),
        )
        .await
        .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?
        .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?;
    }
    let mut joined = false;
    let mut emotes_started = false;
    loop {
        let frame = tokio::time::timeout(
            Duration::from_secs(if joined { 300 } else { 20 }),
            socket.next(),
        )
        .await
        .map_err(|_| {
            ReaderFailure::Transient("Twitch has no answer for this channel. Check its name.")
        })?
        .ok_or(ReaderFailure::Transient(TWITCH_UNREACHABLE))?
        .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?;
        match frame {
            Message::Text(text) => {
                for line in text.split("\r\n") {
                    let command = irc_command(line);
                    if command.split_whitespace().next() == Some("RECONNECT") {
                        return Err(ReaderFailure::Reconnect);
                    }
                    if command == "NOTICE * :Login authentication failed" {
                        return Err(ReaderFailure::Terminal(
                            "Twitch refused anonymous access. Try again later.",
                        ));
                    }
                    if let Some(ping) = line.strip_prefix("PING ") {
                        tokio::time::timeout(
                            Duration::from_secs(10),
                            socket.send(Message::Text(format!("PONG {ping}\r\n").into())),
                        )
                        .await
                        .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?
                        .map_err(|_| ReaderFailure::Transient(TWITCH_UNREACHABLE))?;
                    } else {
                        let acknowledged = irc_line(&mut *feed.lock().await, line, channel);
                        if acknowledged && !emotes_started {
                            if let Some(id) = line
                                .strip_prefix('@')
                                .and_then(|tags| tags.split_once(' '))
                                .and_then(|(tags, _)| {
                                    tags.split(';').find_map(|tag| tag.strip_prefix("room-id="))
                                })
                            {
                                emotes_started = true;
                                start_emote_load(feed.clone(), "twitch", id.to_owned()).await;
                            }
                        }
                        if acknowledged {
                            joined = true;
                            status(feed, 0, "connected", "Reading public chat · no sign-in").await;
                        }
                    }
                }
            }
            Message::Close(_) => return Err(ReaderFailure::Transient(TWITCH_UNREACHABLE)),
            _ => {}
        }
    }
}
async fn get_json(
    http: &reqwest::Client,
    endpoint: &str,
    key: &str,
    params: &[(&str, &str)],
) -> Result<Value, ReaderFailure> {
    let url = format!("https://www.googleapis.com/youtube/v3/{endpoint}");
    read_json(http.get(url).header("X-Goog-Api-Key", key).query(params)).await
}
async fn read_json(request: reqwest::RequestBuilder) -> Result<Value, ReaderFailure> {
    let mut response = request
        .send()
        .await
        .map_err(|_| ReaderFailure::Transient(YOUTUBE_UNREACHABLE))?;
    let code = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ReaderFailure::Transient(YOUTUBE_UNREACHABLE))?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(ReaderFailure::Terminal(
                "YouTube response exceeded the safety limit.",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if matches!(code, 400 | 403)
        && ["errors", "details"].iter().any(|field| {
            parsed["error"][field].as_array().is_some_and(|items| {
                items.iter().any(|item| {
                    matches!(
                        item["reason"].as_str(),
                        Some("keyInvalid" | "API_KEY_INVALID")
                    )
                })
            })
        })
    {
        return Err(ReaderFailure::KeyRejected);
    }
    if matches!(code, 403 | 429) {
        let reasons = parsed["error"]["errors"].as_array();
        if reasons.is_some_and(|items| {
            items.iter().any(|e| {
                matches!(
                    e["reason"].as_str(),
                    Some("quotaExceeded" | "dailyLimitExceeded")
                )
            })
        }) {
            return Err(ReaderFailure::Quota);
        }
        if code == 429
            || reasons.is_some_and(|items| {
                items.iter().any(|e| {
                    matches!(
                        e["reason"].as_str(),
                        Some("rateLimitExceeded" | "userRateLimitExceeded")
                    )
                })
            })
        {
            return Err(ReaderFailure::RateLimit);
        }
        if code == 403
            && reasons.is_some_and(|items| items.iter().any(|e| e["reason"] == "liveChatEnded"))
        {
            return Err(ReaderFailure::Ended);
        }
    }
    match code {
        200 if !parsed.is_null() => Ok(parsed),
        200 => Err(ReaderFailure::Terminal(
            "YouTube returned an unreadable response. Connect again later.",
        )),
        401 | 403 => Err(ReaderFailure::Terminal(
            "YouTube refused access. Check the API key and enabled API, then connect again.",
        )),
        500..=599 => Err(ReaderFailure::Transient(YOUTUBE_UNREACHABLE)),
        _ => Err(ReaderFailure::Terminal(
            "YouTube could not load this public stream. Check the video link.",
        )),
    }
}
fn number(v: &Value) -> Option<u64> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_u64())
}
fn apply_youtube_page(feed: &mut Feed, page: &Value) -> Result<u64, ReaderFailure> {
    let items = page["items"]
        .as_array()
        .ok_or("YouTube returned an invalid chat response.")?;
    for item in items {
        let snippet = &item["snippet"];
        match snippet["type"].as_str().unwrap_or("") {
            "tombstone" => feed.remove("youtube", item["id"].as_str().unwrap_or("")),
            "messageDeletedEvent" => feed.remove(
                "youtube",
                snippet["messageDeletedDetails"]["deletedMessageId"]
                    .as_str()
                    .unwrap_or(""),
            ),
            "userBannedEvent" => feed.remove_author(
                "youtube",
                snippet["userBannedDetails"]["bannedUserDetails"]["channelId"]
                    .as_str()
                    .unwrap_or(""),
            ),
            kind => {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                let Some(author) = item["authorDetails"]["displayName"].as_str() else {
                    continue;
                };
                let (entry_kind, message, event) = match kind {
                    "textMessageEvent" => (
                        "msg",
                        snippet["displayMessage"].as_str().unwrap_or("").to_owned(),
                        None,
                    ),
                    "superChatEvent" => {
                        let detail = &snippet["superChatDetails"];
                        let amount =
                            clean(detail["amountDisplayString"].as_str().unwrap_or(""), 40);
                        let mut event = ChatEvent::new("superchat", "superchat");
                        event.amount = (!amount.is_empty()).then_some(amount);
                        (
                            "superchat",
                            detail["userComment"].as_str().unwrap_or("").to_owned(),
                            Some(event),
                        )
                    }
                    "superStickerEvent" => {
                        let detail = &snippet["superStickerDetails"];
                        let amount =
                            clean(detail["amountDisplayString"].as_str().unwrap_or(""), 40);
                        let mut event = ChatEvent::new("sticker", "sticker");
                        event.amount = (!amount.is_empty()).then_some(amount);
                        (
                            "sticker",
                            detail["superStickerMetadata"]["altText"]
                                .as_str()
                                .unwrap_or("")
                                .to_owned(),
                            Some(event),
                        )
                    }
                    "newSponsorEvent" => {
                        let detail = &snippet["newSponsorDetails"];
                        let code = if detail["isUpgrade"] == true {
                            "member_upgrade"
                        } else {
                            "member"
                        };
                        let mut event = ChatEvent::new("member", code);
                        event.tier = detail["memberLevelName"].as_str().map(|s| clean(s, 80));
                        ("member", String::new(), Some(event))
                    }
                    "memberMilestoneChatEvent" => {
                        let detail = &snippet["memberMilestoneChatDetails"];
                        let mut event = ChatEvent::new("member", "milestone");
                        event.months = number(&detail["memberMonth"]);
                        event.tier = detail["memberLevelName"].as_str().map(|s| clean(s, 80));
                        (
                            "member",
                            detail["userComment"].as_str().unwrap_or("").to_owned(),
                            Some(event),
                        )
                    }
                    "membershipGiftingEvent" => {
                        let detail = &snippet["membershipGiftingDetails"];
                        let mut event = ChatEvent::new("giftmember", "giftmember");
                        event.count = number(&detail["giftMembershipsCount"]);
                        event.tier = detail["giftMembershipsLevelName"]
                            .as_str()
                            .map(|s| clean(s, 80));
                        ("giftmember", String::new(), Some(event))
                    }
                    "giftMembershipReceivedEvent" => {
                        let detail = &snippet["giftMembershipReceivedDetails"];
                        let mut event = ChatEvent::new("member", "gift_received");
                        event.tier = detail["memberLevelName"].as_str().map(|s| clean(s, 80));
                        ("member", String::new(), Some(event))
                    }
                    _ => {
                        feed.unknown_event(1);
                        continue;
                    }
                };
                feed.push_identity(
                    "youtube",
                    id,
                    item["authorDetails"]["channelId"].as_str().unwrap_or(""),
                    author,
                    &message,
                    (None, identity::youtube(&item["authorDetails"])),
                );
                feed.decorate("youtube", id, |entry| {
                    entry.kind = entry_kind;
                    entry.event = event;
                });
            }
        }
    }
    if page.get("offlineAt").is_some_and(|v| !v.is_null()) {
        return Err(ReaderFailure::Ended);
    }
    Ok(page["pollingIntervalMillis"]
        .as_u64()
        .unwrap_or(10_000)
        .max(5_000))
}
async fn youtube(
    feed: &Mutex<Feed>,
    input: &Connect,
    channels: Arc<std::sync::Mutex<channels::Channels>>,
    broadcasting: Arc<std::sync::atomic::AtomicBool>,
    handle_schedule: &Mutex<HandleSchedule>,
) -> Result<(), ReaderFailure> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not initialize the YouTube connection.")?;
    let http = &http;
    youtube_with_remember(
        feed,
        input,
        |endpoint, params| async move {
            let pairs: Vec<_> = params
                .iter()
                .map(|(k, v): &(&str, String)| (*k, v.as_str()))
                .collect();
            get_json(http, endpoint, &input.api_key, &pairs).await
        },
        Some(channels),
        &broadcasting,
        handle_schedule,
    )
    .await
}
#[cfg(test)]
async fn youtube_with<F, R>(
    feed: &Mutex<Feed>,
    input: &Connect,
    get: F,
) -> Result<(), ReaderFailure>
where
    F: FnMut(&'static str, Vec<(&'static str, String)>) -> R,
    R: std::future::Future<Output = Result<Value, ReaderFailure>>,
{
    let broadcasting = std::sync::atomic::AtomicBool::new(true);
    let handle_schedule = Mutex::new(HandleSchedule::new());
    youtube_with_remember(feed, input, get, None, &broadcasting, &handle_schedule).await
}
async fn youtube_with_remember<F, R>(
    feed: &Mutex<Feed>,
    input: &Connect,
    mut get: F,
    channels: Option<Arc<std::sync::Mutex<channels::Channels>>>,
    broadcasting: &std::sync::atomic::AtomicBool,
    handle_schedule: &Mutex<HandleSchedule>,
) -> Result<(), ReaderFailure>
where
    F: FnMut(&'static str, Vec<(&'static str, String)>) -> R,
    R: std::future::Future<Output = Result<Value, ReaderFailure>>,
{
    let video_id = if !input.video.is_empty() {
        input.video.clone()
    } else {
        loop {
            let resolve = {
                let mut schedule = handle_schedule.lock().await;
                if tokio::time::Instant::now() >= schedule.next
                    && (schedule.first || broadcasting.load(std::sync::atomic::Ordering::Relaxed))
                {
                    schedule.first = false;
                    schedule.next = tokio::time::Instant::now() + Duration::from_secs(60);
                    true
                } else {
                    false
                }
            };
            if resolve {
                if let Some(video) = resolve_youtube_live(&mut get, &input.channel).await? {
                    break video;
                }
            }
            status(
                feed,
                1,
                "waiting",
                "Waiting for a live stream on this channel",
            )
            .await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    feed.lock().await.youtube_video = Some(video_id.clone());
    let video = get(
        "videos",
        vec![
            ("part", "snippet,liveStreamingDetails".into()),
            (
                "fields",
                "items(snippet(channelId,channelTitle),liveStreamingDetails(activeLiveChatId))"
                    .into(),
            ),
            ("id", video_id),
        ],
    )
    .await?;
    if input.channel.is_empty() {
        if let Some(channel_id) = video["items"][0]["snippet"]["channelId"]
            .as_str()
            .filter(|id| id.starts_with("UC") && id.len() == 24)
        {
            if let Some(channels) = &channels {
                let _ = channels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set(1, Some(channel_id.into()));
            }
            let display = video["items"][0]["snippet"]["channelTitle"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(channel_id);
            feed.lock().await.snapshot.providers[1].channel = Some(clean(display, 80));
        }
    }
    let chat_id = video["items"][0]["liveStreamingDetails"]["activeLiveChatId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("This video has no active live chat. Paste the link to your current live video.")?
        .to_owned();
    let mut page_token = String::new();
    let mut pacing = YoutubePoll::default();
    loop {
        status(feed, 1, "connected", "Reading public live chat").await;
        let mut params = vec![
            ("part", "snippet,authorDetails".into()),
            ("liveChatId", chat_id.clone()),
            ("maxResults", "200".into()),
        ];
        if !page_token.is_empty() {
            params.push(("pageToken", page_token.clone()));
        }
        let page = get("liveChat/messages", params).await?;
        let (wait, added) = {
            let mut feed = feed.lock().await;
            let before = feed.seq;
            let wait = apply_youtube_page(&mut feed, &page)?;
            (wait, feed.seq > before)
        };
        page_token = page["nextPageToken"]
            .as_str()
            .ok_or("YouTube did not return a chat continuation. Connect again.")?
            .into();
        tokio::time::sleep(pacing.delay(wait, added)).await;
    }
}
async fn resolve_youtube_live<F, R>(
    get: &mut F,
    channel: &str,
) -> Result<Option<String>, ReaderFailure>
where
    F: FnMut(&'static str, Vec<(&'static str, String)>) -> R,
    R: std::future::Future<Output = Result<Value, ReaderFailure>>,
{
    let identifier = if channel.starts_with("UC") && channel.len() == 24 {
        "id"
    } else {
        "forHandle"
    };
    let channels = get(
        "channels",
        vec![
            ("part", "contentDetails".into()),
            (identifier, channel.into()),
            (
                "fields",
                "items(contentDetails(relatedPlaylists(uploads)))".into(),
            ),
        ],
    )
    .await?;
    let Some(uploads) =
        channels["items"][0]["contentDetails"]["relatedPlaylists"]["uploads"].as_str()
    else {
        return Ok(None);
    };
    let playlist = get(
        "playlistItems",
        vec![
            ("part", "contentDetails".into()),
            ("playlistId", uploads.into()),
            ("maxResults", "50".into()),
            ("fields", "items(contentDetails(videoId))".into()),
        ],
    )
    .await?;
    let ids: Vec<&str> = playlist["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["contentDetails"]["videoId"].as_str())
        .filter(|id| {
            id.len() == 11
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        .collect();
    if ids.is_empty() {
        return Ok(None);
    }
    let videos = get(
        "videos",
        vec![
            ("part", "liveStreamingDetails".into()),
            ("id", ids.join(",")),
            (
                "fields",
                "items(id,liveStreamingDetails(activeLiveChatId))".into(),
            ),
        ],
    )
    .await?;
    Ok(videos["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| {
            item["liveStreamingDetails"]["activeLiveChatId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        })
        .and_then(|item| item["id"].as_str())
        .map(str::to_owned))
}
struct Web {
    language: crate::language::Language,
    token: String,
    feed: Arc<Mutex<Feed>>,
    tiktok: bool,
}

fn scoped_overlay_token(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"Mora TikTok chat overlay v1\0");
    hash.update(token.as_bytes());
    format!("{:x}", hash.finalize())
}

fn viewer_routes(ctx: Arc<Web>) -> axum::Router {
    axum::Router::new()
        .route("/", axum::routing::get(page))
        .route("/state", axum::routing::get(web_state))
        .route("/e/{key}", axum::routing::get(web_emote))
        .with_state(ctx)
}

fn audience_headers() -> [(axum::http::HeaderName, &'static str); 4] {
    let mut headers = crate::loopback::html_headers();
    // Only the embedded, bundled font is allowed; no remote font or media origin.
    headers[3].1 = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; font-src data:; img-src 'self' data:";
    headers
}

fn audience_page() -> &'static str {
    include_str!(concat!(env!("OUT_DIR"), "/audience.html"))
}
#[derive(Deserialize)]
struct Token {
    token: Option<String>,
    after: Option<u64>,
    limit: Option<usize>,
}
async fn page(
    axum::extract::State(ctx): axum::extract::State<Arc<Web>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Token>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !crate::loopback::guard(&headers, q.token.as_deref(), &ctx.token) {
        return crate::loopback::forbidden();
    }
    (audience_headers(), ctx.language.page(audience_page())).into_response()
}
async fn web_state(
    axum::extract::State(ctx): axum::extract::State<Arc<Web>>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Token>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !crate::loopback::guard(&headers, q.token.as_deref(), &ctx.token) {
        return crate::loopback::forbidden();
    }
    let update = ctx.feed.lock().await.update(
        q.after,
        q.limit.unwrap_or(7).clamp(1, 7),
        if ctx.tiktok {
            "tiktok-overlay"
        } else {
            "stream"
        },
    );
    let body = serde_json::json!({
        "identity_revision": update.identity_revision, "name_style": update.name_style,
        "bubble_look": update.bubble_look, "hide_marks": update.hide_marks || ctx.tiktok,
        "settings": {"emote_providers": update.settings.emote_providers},
        "messages": update.messages, "retained": update.retained, "cursor": update.cursor,
    })
    .to_string();
    (crate::loopback::json_headers(), body).into_response()
}
async fn web_emote(
    axum::extract::State(ctx): axum::extract::State<Arc<Web>>,
    axum::extract::Path(key): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Token>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !crate::loopback::guard(&headers, q.token.as_deref(), &ctx.token) {
        return crate::loopback::forbidden();
    }
    match image_for(&ctx.feed, &key).await {
        Some((mime, bytes)) => (
            [
                (axum::http::header::CONTENT_TYPE, mime),
                (axum::http::header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}
// unit: chat providers and storage faked at the audience seams; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    /// unit: the live read goes to Twitch's website; this pins how its answer is read.
    #[test]
    fn twitch_website_answer_gives_the_count_off_air_or_nothing() {
        use serde_json::json;
        let live = json!({"data":{"user":{"stream":{"viewersCount":35993}}}});
        assert_eq!(twitch_web_viewers(&live), Some((true, Some(35993))));
        let off = json!({"data":{"user":{"stream":null}}});
        assert_eq!(twitch_web_viewers(&off), Some((false, None)));
        for unusable in [
            json!({"data":{"user":null}}),
            json!({"errors":[{"message":"service error"}]}),
            json!({"data":{"user":{}}}),
        ] {
            assert_eq!(twitch_web_viewers(&unusable), None, "{unusable}");
        }
    }
    #[tokio::test]
    async fn image_bursts_wait_for_capacity_instead_of_losing_visible_pictures() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let service = Service::new();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for i in 0..16u8 {
            let key = format!("ss-{i:032x}");
            service.feed.lock().await.emotes.add_test_asset(&key);
            let feed = service.feed.clone();
            let gate = gate.clone();
            let active = active.clone();
            let peak = peak.clone();
            tasks.push(tokio::spawn(async move {
                image_for_with(&feed, &key, |_| async move {
                    let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(count, Ordering::SeqCst);
                    let permit = gate.acquire().await.unwrap();
                    permit.forget();
                    active.fetch_sub(1, Ordering::SeqCst);
                    Some(("image/png", vec![i]))
                })
                .await
            }));
        }
        for _ in 0..30 {
            tokio::task::yield_now().await;
        }
        let before_release = peak.load(Ordering::SeqCst);
        gate.add_permits(16);
        let results = futures_util::future::join_all(tasks).await;
        assert!(before_release <= 8, "network concurrency remains bounded");
        assert_eq!(
            results
                .into_iter()
                .map(|r| r.unwrap().unwrap().1[0])
                .collect::<Vec<_>>(),
            (0..16).collect::<Vec<_>>(),
            "every visible image must eventually receive its own bytes"
        );
    }
    #[tokio::test]
    async fn cancelled_image_owner_releases_waiters_and_allows_immediate_retry() {
        let service = Service::new();
        let key = format!("ss-{}", "d".repeat(32));
        service.feed.lock().await.emotes.add_test_asset(&key);
        let (started, ready) = tokio::sync::oneshot::channel();
        let feed = service.feed.clone();
        let first_key = key.clone();
        let task = tokio::spawn(async move {
            image_for_with(&feed, &first_key, |_| async move {
                let _ = started.send(());
                std::future::pending().await
            })
            .await
        });
        ready.await.unwrap();
        task.abort();
        let _ = task.await;
        let retry = image_for_with(&service.feed, &key, |_| async {
            Some(("image/png", vec![7]))
        });
        tokio::pin!(retry);
        assert!(
            matches!(futures_util::poll!(&mut retry),std::task::Poll::Ready(Some(("image/png",bytes))) if bytes==[7]),
            "cancelled requests must not leave an in-flight tombstone or suppress retries"
        );
    }
    #[tokio::test]
    async fn completed_emote_requests_read_fresh_bytes_and_recover_immediately() {
        let service = Service::new();
        let key = format!("ss-{}", "b".repeat(32));
        service.feed.lock().await.emotes.add_test_asset(&key);
        let first = image_for_with(&service.feed, &key, |_| async {
            Some(("image/png", vec![1]))
        })
        .await;
        let changed = image_for_with(&service.feed, &key, |_| async {
            Some(("image/png", vec![2]))
        })
        .await;
        assert_eq!(first.unwrap().1, vec![1]);
        assert_eq!(
            changed.unwrap().1,
            vec![2],
            "a completed image response must not hide updated provider bytes"
        );
    }
    #[tokio::test]
    async fn failed_emote_fetch_can_recover_on_the_next_request() {
        let service = Service::new();
        let failed_key = format!("ss-{}", "c".repeat(32));
        service.feed.lock().await.emotes.add_test_asset(&failed_key);
        assert!(
            image_for_with(&service.feed, &failed_key, |_| async { None })
                .await
                .is_none()
        );
        let recovered = image_for_with(&service.feed, &failed_key, |_| async {
            Some(("image/png", vec![3]))
        })
        .await;
        assert_eq!(
            recovered.unwrap().1,
            vec![3],
            "a previous failure must not suppress a successful retry"
        );
    }

    use super::*;

    #[tokio::test]
    async fn settings_load_failures_are_visible_and_protect_the_file_until_reload() {
        let folder = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("chat-settings.json");
        let original = b"{broken-private-fixture";
        std::fs::write(&path, original).unwrap();
        let service = Service::new();
        service.settings_at(path.clone()).await;
        let update = service.updates(None, false, "dock").await;
        let error = update.settings_error.unwrap();
        assert!(error.contains("original file is unchanged"));
        assert!(!serde_json::to_string(&update)
            .unwrap()
            .contains("broken-private-fixture"));
        let changed = settings::ChatSettings {
            hide_bots: true,
            ..Default::default()
        };
        assert_eq!(
            service.set_settings(changed.clone()).await.unwrap_err(),
            error
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(
            !service
                .updates(None, false, "dock")
                .await
                .settings
                .hide_bots
        );
        std::fs::write(&path, br#"{"dock_text":"L"}"#).unwrap();
        service.settings_at(path.clone()).await;
        assert!(service
            .updates(None, false, "dock")
            .await
            .settings_error
            .is_none());
        service.set_settings(changed).await.unwrap();
        assert!(settings::Store::new().load(path).hide_bots);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn active_badge_definitions_survive_token_rotation_and_clear_on_sign_out_or_channel_change(
    ) {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        let key = ("moderator".into(), "1".into());
        feed.twitch_art.insert(
            key.clone(),
            twitch_badges::Art {
                image: "previous".into(),
                title: "Mod".into(),
            },
        );
        feed.begin_badge_refresh(0);
        assert_eq!(feed.twitch_art[&key].image, "previous");
        feed.begin_badge_refresh(1);
        assert!(feed.twitch_art.is_empty());
        feed.twitch_art.insert(
            key,
            twitch_badges::Art {
                image: "new".into(),
                title: "Mod".into(),
            },
        );
        feed.clear_source("twitch");
        assert!(feed.twitch_art.is_empty());
    }

    #[tokio::test]
    async fn twitch_wire_versions_restyle_retained_rows_without_exposing_wire_metadata() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        irc_line(&mut feed, "@id=badges;user-id=7;display-name=Viewer;badges=partner/1,predictions/blue-1,subscriber/6,lead_moderator/1;badge-info=subscriber/36 :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #room :Hello", "room");
        for (set, version, title) in [
            ("partner", "1", "Partner"),
            ("predictions", "blue-1", "Predicted Blue"),
            ("subscriber", "6", "Channel subscriber"),
            ("lead_moderator", "1", "Lead moderator"),
        ] {
            feed.twitch_art.insert(
                (set.into(), version.into()),
                twitch_badges::Art {
                    image: "data:image/png;base64,iVBORw0KGgo=".into(),
                    title: title.into(),
                },
            );
        }
        apply_twitch_art(&mut feed);
        let revision = feed.identity_revision;
        apply_twitch_art(&mut feed);
        assert_eq!(
            feed.identity_revision, revision,
            "the docks redraw only when a badge changed"
        );
        let badges = &feed.snapshot.messages[0].badges;
        assert_eq!(badges.len(), 4);
        assert!(badges
            .iter()
            .all(|badge| badge.image.is_some() && badge.title.is_some()));
        assert_eq!(badges[2].value, Some(36));
        assert_eq!(badges[1].title.as_deref(), Some("Predicted Blue"));
        assert_eq!(badges[3].title.as_deref(), Some("Lead moderator"));
        let json = serde_json::to_string(&feed.update(None, LIMIT, "dock")).unwrap();
        assert!(!json.contains("set_id") && !json.contains("blue-1"));
        feed.twitch_art.clear();
        apply_twitch_art(&mut feed);
        assert!(feed.snapshot.messages[0]
            .badges
            .iter()
            .all(|badge| badge.image.is_none() && badge.title.is_none()));
    }

    #[tokio::test]
    async fn twitch_action_notice_bits_and_replies_are_structured() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        irc_line(&mut feed, "@id=action;user-id=7;display-name=Viewer;emotes=25:0-4;first-msg=1;reply-parent-display-name=Mod;reply-parent-msg-body=Earlier :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #room :\u{1}ACTION Kappa\u{1}", "room");
        let action = feed.snapshot.messages.back().unwrap();
        assert_eq!(action.text, "Kappa");
        assert_eq!(action.parts[0].kind, "emote");
        assert!(action.action && action.first_message);
        assert_eq!(action.reply.as_ref().unwrap().author, "Mod");
        assert_eq!(action.login, "viewer");
        irc_line(&mut feed, "@id=bits;user-id=7;display-name=Viewer;bits=250 :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #room :Cheer250", "room");
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "bits");
        assert_eq!(
            feed.snapshot
                .messages
                .back()
                .unwrap()
                .event
                .as_ref()
                .unwrap()
                .count,
            Some(250)
        );
        irc_line(&mut feed,"@id=resub;msg-id=resub;display-name=Viewer;msg-param-cumulative-months=14;msg-param-sub-plan=2000 :tmi.twitch.tv USERNOTICE #room :Still here","room");
        let resub = feed
            .snapshot
            .messages
            .back()
            .unwrap()
            .event
            .as_ref()
            .unwrap();
        assert_eq!(resub.months, Some(14));
        assert_eq!(resub.tier.as_deref(), Some("Tier 2"));
        assert_eq!(resub.code, "resub");
        irc_line(&mut feed, "@id=mass;msg-id=submysterygift;display-name=Gifter;msg-param-mass-gift-count=5;msg-param-community-gift-id=batch :tmi.twitch.tv USERNOTICE #room", "room");
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "gift");
        let before = feed.snapshot.messages.len();
        irc_line(&mut feed, "@id=gift-one;msg-id=subgift;display-name=Gifter;msg-param-community-gift-id=batch :tmi.twitch.tv USERNOTICE #room", "room");
        assert_eq!(
            feed.snapshot.messages.len(),
            before,
            "matching individual gifts fold into the mystery gift card"
        );
        irc_line(&mut feed, "@id=raid;msg-id=raid;msg-param-displayName=Raider;msg-param-viewerCount=42 :tmi.twitch.tv USERNOTICE #room", "room");
        assert_eq!(feed.snapshot.messages.back().unwrap().kind, "raid");
        assert_eq!(
            feed.snapshot
                .messages
                .back()
                .unwrap()
                .event
                .as_ref()
                .unwrap()
                .count,
            Some(42)
        );
        irc_line(&mut feed, "@id=streak;msg-id=viewermilestone;display-name=Viewer;msg-param-category=watch-streak;msg-param-value=7 :tmi.twitch.tv USERNOTICE #room :wait w.", "room");
        let streak = feed
            .snapshot
            .messages
            .back()
            .unwrap()
            .event
            .clone()
            .unwrap();
        assert_eq!(
            (streak.code, streak.count, streak.amount),
            ("watchstreak", Some(7), None)
        );
        irc_line(&mut feed, "@id=badge;msg-id=bitsbadgetier;display-name=Viewer;msg-param-threshold=1000 :tmi.twitch.tv USERNOTICE #room", "room");
        let badge = feed
            .snapshot
            .messages
            .back()
            .unwrap()
            .event
            .clone()
            .unwrap();
        assert_eq!((badge.code, badge.count), ("bitsbadgetier", Some(1000)));
    }
    #[tokio::test]
    async fn twitch_chat_gifs_reach_the_renderers_as_guarded_images() {
        // The wire shape of Twitch's documented PRIVMSG example: the caption is the text and
        // the gifs tag carries its range, GIF id and the URL to fetch unmodified.
        let url = "https://media4.giphy.com/media/v1.Y2lkPTc5MGI3NjEx/joSNxeswxuc74Juo8X/giphy.gif?cid=790b7611&rid=giphy.gif&ct=g";
        let service = Service::new();
        {
            let mut feed = service.feed.lock().await;
            irc_line(&mut feed, &format!("@badges=;color=;display-name=Viewer;emotes=;gifs=0-33|joSNxeswxuc74Juo8X|{url};id=gif-1;user-id=1 :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #room :[Y A Y Yes GIF by Djemilah Birnie]"), "room");
            irc_line(&mut feed, "@display-name=Viewer;gifs=0-4|x|https://evil.invalid/x.gif;id=gif-2;user-id=1 :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #room :[GIF]", "room");
        }
        let (message, stray) = {
            let feed = service.feed.lock().await;
            let messages = &feed.snapshot.messages;
            (messages[0].clone(), messages[1].clone())
        };
        assert_eq!(
            message.text, "[Y A Y Yes GIF by Djemilah Birnie]",
            "filters and highlights read the caption"
        );
        assert_eq!(message.parts.len(), 1);
        let part = &message.parts[0];
        assert_eq!(
            (part.kind, part.text.as_str()),
            ("gif", "[Y A Y Yes GIF by Djemilah Birnie]")
        );
        let key = part.key.clone().unwrap();
        let json = serde_json::to_string(&message).unwrap();
        assert!(
            !json.contains("giphy"),
            "renderers get an opaque local key, never the GIPHY URL"
        );
        let fetched = std::sync::Mutex::new(None);
        let image = image_for_with(&service.feed, &key, |requested| {
            *fetched.lock().unwrap() = Some(requested.to_string());
            async { Some(("image/gif", b"GIF89a".to_vec())) }
        })
        .await;
        assert_eq!(image, Some(("image/gif", b"GIF89a".to_vec())));
        assert_eq!(fetched.lock().unwrap().as_deref(), Some(url));
        assert_eq!(
            (stray.parts.len(), stray.parts[0].kind),
            (1, "text"),
            "a GIF outside GIPHY's media hosts stays its caption"
        );
    }
    #[tokio::test]
    async fn hidden_login_does_not_remove_retained_rows_or_stop_moderation() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        feed.settings = settings::ChatSettings {
            hidden_people: vec!["@mixed".into()],
            ..Default::default()
        }
        .validate()
        .unwrap();
        for source in SOURCES {
            feed.push(source, "one", "account", "Display", "hello");
            feed.decorate(source, "one", |entry| entry.login = "MiXeD".into());
        }
        assert_eq!(
            feed.snapshot.messages.len(),
            4,
            "filter settings do not delete retained entries"
        );
        assert_eq!(feed.update(None, LIMIT, "dock").hidden_dock, 4);
        feed.remove_author("twitch", "account");
        assert_eq!(
            feed.update(None, LIMIT, "dock").hidden_dock,
            3,
            "moderation still removes a hidden row"
        );
        feed.settings.hidden_people.clear();
        assert_eq!(
            feed.update(None, LIMIT, "dock").hidden_dock,
            0,
            "unhiding restores the three retained rows"
        );
    }

    #[tokio::test]
    async fn stream_filters_before_the_seven_message_limit() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        feed.settings.hide_bots = true;
        for n in 0..20 {
            let id = format!("bot-{n}");
            feed.push("twitch", &id, "bot", "NightBot", "automated");
            feed.decorate("twitch", &id, |entry| entry.login = "nightbot".into());
        }
        for n in 0..3 {
            feed.push(
                "twitch",
                &format!("viewer-{n}"),
                "viewer",
                "Viewer",
                "hello",
            );
        }
        let update = feed.update(None, 7, "stream");
        assert_eq!(update.messages.len(), 3);
        assert_eq!(update.retained.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn concurrent_emote_images_share_one_in_flight_fetch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let service = Service::new();
        let key = format!("ss-{}", "a".repeat(32));
        service.feed.lock().await.emotes.add_test_asset(&key);
        let count = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let first_feed = service.feed.clone();
        let first_key = key.clone();
        let first_count = count.clone();
        let first = tokio::spawn(async move {
            image_for_with(&first_feed, &first_key, |_| async move {
                first_count.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                let _ = finish_rx.await;
                Some(("image/png", b"image".to_vec()))
            })
            .await
        });
        started_rx.await.unwrap();
        let second_count = count.clone();
        let second = image_for_with(&service.feed, &key, |_| async move {
            second_count.fetch_add(1, Ordering::SeqCst);
            None
        });
        tokio::pin!(second);
        assert!(matches!(
            futures_util::poll!(&mut second),
            std::task::Poll::Pending
        ));
        finish_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap().1, b"image");
        assert_eq!(second.await.unwrap().1, b"image");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn chat_summary_counts_only_new_entries_during_the_broadcast() {
        let service = Service::new();
        status(&service.feed, 0, "connected", "Reading").await;
        service
            .feed
            .lock()
            .await
            .push("twitch", "before", "one", "Viewer", "before");
        service.begin_summary().await;
        {
            let mut feed = service.feed.lock().await;
            feed.push("twitch", "during", "one", "Viewer", "during");
            feed.push("twitch", "during", "one", "Viewer", "duplicate");
            feed.push("twitch", "gift", "one", "Viewer", "");
            feed.decorate("twitch", "gift", |entry| {
                entry.kind = "gift";
                let mut event = ChatEvent::new("gift", "submysterygift");
                event.count = Some(5);
                entry.event = Some(event);
            });
        }
        let summary = service.end_summary().await;
        service
            .feed
            .lock()
            .await
            .push("twitch", "after", "one", "Viewer", "after");
        assert_eq!(summary.counts[0].messages, 1);
        assert_eq!(
            (summary.counts[0].gift_events, summary.counts[0].gifted),
            (1, 5)
        );
        assert!(summary.connected[0]);
        assert!(!summary.partial[0]);
        let saved = serde_json::to_string(&summary).unwrap();
        assert!(
            !saved.contains("Viewer") && !saved.contains("during"),
            "count-only chat summary must not store viewer content"
        );
    }
    #[tokio::test]
    async fn summary_viewers_average_the_streamed_platforms_while_live() {
        let service = Service::new();
        service.set_stream_outputs(vec!["twitch", "kick"]).await;
        service.feed.lock().await.set_viewers(0, true, Some(100));
        service.sample_summary_viewers().await; // before the broadcast: not counted
        service.begin_summary().await;
        for (twitch, youtube, kick) in [
            (Some(100), Some(7), None),
            (Some(300), Some(7), None),
            (Some(200), Some(7), Some(5)),
        ] {
            {
                let mut feed = service.feed.lock().await;
                feed.set_viewers(0, true, twitch);
                feed.set_viewers(1, true, youtube); // not an output
                match kick {
                    Some(count) => feed.set_viewers(3, true, Some(count)),
                    None => feed.set_viewers(3, false, None),
                }
            }
            service.sample_summary_viewers().await;
        }
        let summary = service.end_summary().await;
        let twitch = summary.viewers[0].as_ref().expect("Twitch counted");
        assert_eq!((twitch.average, twitch.highest), (200, 300));
        assert!(
            summary.viewers[1].is_none(),
            "a platform Mora did not stream to is not counted"
        );
        assert!(summary.viewers[2].is_none());
        let kick = summary.viewers[3]
            .as_ref()
            .expect("Kick counted while live");
        assert_eq!((kick.average, kick.highest), (5, 5));
        let mut saved = serde_json::to_value(&summary).unwrap();
        saved.as_object_mut().unwrap().remove("viewers");
        let old: ChatSummary = serde_json::from_value(saved).expect("an older summary loads");
        assert!(
            old.viewers.iter().all(Option::is_none),
            "summaries saved before viewers still load"
        );
    }
    #[tokio::test]
    async fn late_or_interrupted_chat_is_marked_as_partial() {
        let service = Service::new();
        service.begin_summary().await;
        status(&service.feed, 0, "connected", "Reading").await;
        service
            .feed
            .lock()
            .await
            .push("twitch", "one", "viewer", "Viewer", "hello");
        status(&service.feed, 0, "connecting", "Reconnecting").await;
        let summary = service.end_summary().await;
        assert!(summary.connected[0]);
        assert!(summary.partial[0]);
        assert_eq!(summary.counts[0].messages, 1);
    }

    #[tokio::test]
    async fn youtube_handle_discovers_the_current_live_video_and_waits_when_none() {
        let mut requests = Vec::new();
        let mut fetch = |endpoint, params: Vec<(&'static str, String)>| {
            requests.push((endpoint, params));
            async move {
                Ok(match endpoint {
                    "channels" => {
                        serde_json::json!({"items":[{"contentDetails":{"relatedPlaylists":{"uploads":"playlist"}}}]})
                    }
                    "playlistItems" => {
                        serde_json::json!({"items":[{"contentDetails":{"videoId":"abcdefghijk"}},{"contentDetails":{"videoId":"zyxwvutsrqp"}}]})
                    }
                    _ => {
                        serde_json::json!({"items":[{"id":"abcdefghijk","liveStreamingDetails":{}},{"id":"zyxwvutsrqp","liveStreamingDetails":{"activeLiveChatId":"live-chat"}}]})
                    }
                })
            }
        };
        assert_eq!(
            resolve_youtube_live(&mut fetch, "creator").await.unwrap(),
            Some("zyxwvutsrqp".into())
        );
        assert_eq!(requests[0].0, "channels");
        assert!(requests[0]
            .1
            .iter()
            .any(|(key, value)| *key == "forHandle" && value == "creator"));
        let mut no_live = |endpoint, _| async move {
            Ok(match endpoint {
                "channels" => {
                    serde_json::json!({"items":[{"contentDetails":{"relatedPlaylists":{"uploads":"playlist"}}}]})
                }
                "playlistItems" => serde_json::json!({"items":[]}),
                _ => unreachable!(),
            })
        };
        assert_eq!(
            resolve_youtube_live(&mut no_live, "creator").await.unwrap(),
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_handle_uses_no_quota_until_broadcast_and_limits_resolution_to_one_minute() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let service = Service::new();
        let feed = service.feed.clone();
        let broadcasting = Arc::new(AtomicBool::new(false));
        let gate = broadcasting.clone();
        let handle_schedule = Arc::new(Mutex::new(HandleSchedule::new()));
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let task = tokio::spawn(async move {
            youtube_with_remember(
                &feed,
                &Connect {
                    source: "youtube".into(),
                    channel: "creator".into(),
                    video: String::new(),
                    api_key: String::new(),
                    mode: String::new(),
                },
                move |_, _| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { Ok(serde_json::json!({"items":[]})) }
                },
                None,
                &gate,
                &handle_schedule,
            )
            .await
        });
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 1, "Connect tries once");
        for _ in 0..120 {
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "idle waiting must spend no quota"
        );
        broadcasting.store(true, Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        for _ in 0..59 {
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        task.abort();
        let _ = task.await;
    }
    #[tokio::test(start_paused = true)]
    async fn transient_handle_lookup_keeps_the_minute_gate_across_reader_retries() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let service = Service::new();
        let input = Connect {
            source: "youtube".into(),
            channel: "creator".into(),
            video: String::new(),
            api_key: String::new(),
            mode: String::new(),
        };
        let broadcasting = Arc::new(AtomicBool::new(true));
        let schedule = Arc::new(Mutex::new(HandleSchedule::new()));
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        assert!(matches!(
            youtube_with_remember(
                &service.feed,
                &input,
                move |_, _| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { Err(ReaderFailure::Transient("fixture")) }
                },
                None,
                &broadcasting,
                &schedule
            )
            .await,
            Err(ReaderFailure::Transient(_))
        ));
        let feed = service.feed.clone();
        let counted = requests.clone();
        let task = tokio::spawn(async move {
            youtube_with_remember(
                &feed,
                &input,
                move |_, _| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { Ok(serde_json::json!({"items":[]})) }
                },
                None,
                &broadcasting,
                &schedule,
            )
            .await
        });
        tokio::task::yield_now().await;
        for _ in 0..59 {
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        task.abort();
        let _ = task.await;
    }

    #[tokio::test]
    async fn documented_youtube_events_render_distinct_cards() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        let cases = [
            (
                "superChatEvent",
                serde_json::json!({"superChatDetails":{"amountDisplayString":"$5.00","userComment":"Thanks"}}),
                "superchat",
                "superchat",
            ),
            (
                "superStickerEvent",
                serde_json::json!({"superStickerDetails":{"amountDisplayString":"€2.00","superStickerMetadata":{"altText":"Clapping"}}}),
                "sticker",
                "sticker",
            ),
            (
                "newSponsorEvent",
                serde_json::json!({"newSponsorDetails":{"memberLevelName":"Gold","isUpgrade":false}}),
                "member",
                "member",
            ),
            (
                "memberMilestoneChatEvent",
                serde_json::json!({"memberMilestoneChatDetails":{"memberMonth":12,"memberLevelName":"Gold","userComment":"Year one"}}),
                "member",
                "milestone",
            ),
            (
                "membershipGiftingEvent",
                serde_json::json!({"membershipGiftingDetails":{"giftMembershipsCount":5,"giftMembershipsLevelName":"Gold"}}),
                "giftmember",
                "giftmember",
            ),
            (
                "giftMembershipReceivedEvent",
                serde_json::json!({"giftMembershipReceivedDetails":{"memberLevelName":"Gold","gifterChannelId":"giver","associatedMembershipGiftingMessageId":"gift"}}),
                "member",
                "gift_received",
            ),
        ];
        for (n, (kind, detail, entry_kind, label)) in cases.into_iter().enumerate() {
            let mut snippet = serde_json::json!({"type":kind});
            snippet
                .as_object_mut()
                .unwrap()
                .extend(detail.as_object().unwrap().clone());
            let page = serde_json::json!({"items":[{"id":format!("event-{n}"),"snippet":snippet,"authorDetails":{"displayName":"Viewer","channelId":"channel"}}],"pollingIntervalMillis":5000});
            apply_youtube_page(&mut feed, &page).unwrap();
            let entry = feed.snapshot.messages.back().unwrap();
            assert_eq!(entry.kind, entry_kind, "{kind} must use its card kind");
            assert_eq!(entry.event.as_ref().unwrap().code, label);
        }
        let gift = &feed.snapshot.messages[4];
        assert_eq!(gift.event.as_ref().unwrap().count, Some(5));
        assert_eq!(
            feed.snapshot.messages[0]
                .event
                .as_ref()
                .unwrap()
                .amount
                .as_deref(),
            Some("$5.00")
        );
        assert_eq!(feed.snapshot.messages[1].text, "Clapping");
    }
    #[tokio::test]
    async fn no_key_youtube_resumes_its_handle_without_persisting_a_key() {
        let folder = std::env::temp_dir().join(format!(
            "mora-chat-{}",
            streamshift_relay::gen_publish_token()
        ));
        let channel_path = folder.join("channels.json");
        let settings_path = folder.join("settings.json");
        let first = Service::new();
        first.remember_at(channel_path.clone());
        first.settings_at(settings_path.clone()).await;
        let mut no_key = input("youtube", "@creator", "");
        no_key.mode = "no_key".into();
        first
            .connect_using(no_key, |_, _, _| async { Ok(()) })
            .await
            .unwrap();
        let second = Service::new();
        second.remember_at(channel_path.clone());
        second.settings_at(settings_path.clone()).await;
        let resumed = second.resumable().await;
        assert!(resumed.iter().any(|input| input.source == "youtube"
            && input.channel == "@creator"
            && input.mode == "no_key"
            && input.api_key.is_empty()));
        let raw = std::fs::read_to_string(&settings_path).unwrap();
        assert!(
            !raw.contains("api_key") && !raw.contains("creator"),
            "chat settings store only the no-key mode, not a channel or credential"
        );
        let _ = std::fs::remove_file(channel_path);
        let _ = std::fs::remove_file(settings_path);
        let _ = std::fs::remove_dir(folder);
    }

    #[tokio::test(start_paused = true)]
    async fn youtube_five_minute_session_fetches_only_discovery_and_paced_chat() {
        use axum::response::IntoResponse;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let tx = tx.clone();
            let counter = counter.clone();
            async move {
                let uri = request.uri();
                let route = uri.to_string();
                tx.send(route.clone()).unwrap();
                let page = if uri.path() == "/videos" {
                    serde_json::json!({"items":[{"liveStreamingDetails":{"activeLiveChatId":"fixture"}}]})
                } else {
                    serde_json::json!({"items":[{"id":route,"snippet":{"type":"textMessageEvent","displayMessage":"hello"},"authorDetails":{"displayName":"Viewer"}}],"nextPageToken":counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string(),"pollingIntervalMillis":1000})
                };
                ([("content-type", "application/json")], page.to_string()).into_response()
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::new();
        let service = Service::new();
        let feed = service.feed.clone();
        let reader = tokio::spawn(async move {
            youtube_with(
                &feed,
                &Connect {
                    source: "youtube".into(),
                    channel: String::new(),
                    video: "abcdefghijk".into(),
                    api_key: String::new(),
                    mode: String::new(),
                },
                |endpoint, params| {
                    let request = client
                        .get(format!("http://{address}/{endpoint}"))
                        .query(&params);
                    async move {
                        // Keep real socket I/O on real time; pause only the reader's pacing.
                        tokio::time::resume();
                        let result = read_json(request).await;
                        tokio::time::pause();
                        result
                    }
                },
            )
            .await
        });
        let discovery = requests.recv().await.unwrap();
        let query = reqwest::Url::parse(&format!("http://fixture{discovery}")).unwrap();
        assert_eq!(query.path(), "/videos");
        assert!(query.query_pairs().any(|(name, value)| name == "fields"
            && value == "items(snippet(channelId,channelTitle),liveStreamingDetails(activeLiveChatId))"));
        let start = tokio::time::Instant::now();
        let mut pages = 0;
        while tokio::time::Instant::now().duration_since(start) < Duration::from_secs(300) {
            let request = requests.recv().await.unwrap();
            assert!(
                request.starts_with("/liveChat/messages?"),
                "unexpected counter request: {request}"
            );
            pages += 1;
        }
        assert!(
            (60..=61).contains(&pages),
            "5-second pacing must survive the five-minute session: {pages}"
        );
        reader.abort();
        server.abort();
    }

    #[tokio::test]
    async fn youtube_handle_connects_and_replaces_the_current_video() {
        let service = Service::new();
        let key = "youtube_fixture_key_123456789";
        fixture_connect(
            &service,
            input("youtube", "https://youtu.be/abcdefghijk", key),
        )
        .await;
        service
            .connect_using(input("youtube", "@channel", ""), |_, _, input| async move {
                assert_eq!(input.channel, "channel");
                assert!(input.video.is_empty());
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            service.snapshot().await.providers[1].channel.as_deref(),
            Some("channel")
        );
        service.disconnect("youtube").await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn youtube_reader_respects_active_and_idle_request_budgets() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for active in [true, false] {
            let service = Service::new();
            let feed = service.feed.clone();
            let count = Arc::new(AtomicUsize::new(0));
            let requests = count.clone();
            let task = tokio::spawn(async move {
                youtube_with(&feed, &Connect { source:"youtube".into(), channel:String::new(), video:"abcdefghijk".into(), api_key:String::new(), mode:String::new() }, move |endpoint, _| {
                    let page = match endpoint {
                        "videos" => serde_json::json!({"items":[{"snippet":{"channelId":"UCabcdefghijklmnopqrstuv"},"liveStreamingDetails":{"activeLiveChatId":"fixture","concurrentViewers":"1"}}]}),

                        _ => {let id = requests.fetch_add(1,Ordering::SeqCst);serde_json::json!({"items":if active {vec![serde_json::json!({"id":id.to_string(),"snippet":{"type":"textMessageEvent","displayMessage":"message"},"authorDetails":{"displayName":"Viewer"}})]} else {vec![]},"nextPageToken":"next","pollingIntervalMillis":1000})},
                    };
                    async move { Ok(page) }
                }).await
            });
            tokio::task::yield_now().await;
            for _ in 0..59 {
                tokio::time::advance(Duration::from_secs(1)).await;
                tokio::task::yield_now().await;
            }
            assert_eq!(count.load(Ordering::SeqCst), if active { 12 } else { 4 });
            task.abort();
            let _ = task.await;
        }
    }

    #[tokio::test]
    async fn youtube_normal_end_keeps_final_messages_and_other_chats_without_retrying() {
        let service = Service::new();
        status(&service.feed, 0, "connected", "Reading").await;
        let input = Connect {
            source: "youtube".into(),
            channel: String::new(),
            video: "abcdefghijk".into(),
            api_key: String::new(),
            mode: String::new(),
        };
        let requests = std::cell::Cell::new(0);
        run_reader(&service.feed, 1, || {
            youtube_with(&service.feed, &input, |endpoint, _| {
                requests.set(requests.get() + 1);
                async move {
                    Ok(match endpoint {
                        "videos" => serde_json::json!({"items":[{"liveStreamingDetails":{"activeLiveChatId":"chat"}}]}),
                        "liveChat/messages" => serde_json::json!({
                            "offlineAt":"2026-01-01T12:00:00Z",
                            "items":[{"id":"last","authorDetails":{"displayName":"Viewer"},"snippet":{"type":"textMessageEvent","displayMessage":"goodbye"}}]
                        }),
                        _ => panic!("unexpected endpoint"),
                    })
                }
            })
        })
        .await
        .unwrap();
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.providers[1].state, "ended");
        assert_eq!(snapshot.providers[0].state, "connected");
        assert_eq!(snapshot.messages.back().unwrap().text, "goodbye");
        assert_eq!(
            requests.get(),
            2,
            "A completed chat must not retry the ended video"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_interrupted_chat_keeps_trying_and_an_unreadable_page_stops_after_a_few() {
        let service = Service::new();
        let started = tokio::time::Instant::now();
        let attempts = std::cell::RefCell::new(Vec::new());
        run_reader(&service.feed, 1, || {
            attempts.borrow_mut().push(started.elapsed().as_secs());
            let back = attempts.borrow().len() == 12;
            async move {
                if back {
                    Ok(())
                } else {
                    Err(ReaderFailure::Transient("The network is away."))
                }
            }
        })
        .await
        .unwrap();
        let attempts = attempts.into_inner();
        assert_eq!(attempts.len(), 12, "a long outage does not end the chat");
        assert!(
            attempts.windows(2).all(|w| w[1] - w[0] <= 61),
            "{attempts:?}"
        );
        assert_eq!(service.snapshot().await.providers[1].state, "connecting");
        let reads = std::cell::Cell::new(0);
        run_reader(&service.feed, 1, || {
            reads.set(reads.get() + 1);
            async { Err(ReaderFailure::Unreadable("YouTube changed.")) }
        })
        .await
        .unwrap();
        assert_eq!(reads.get(), 4);
        assert_eq!(service.snapshot().await.providers[1].state, "error");
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_that_never_connected_says_why_and_keeps_trying() {
        let service = Service::new();
        let feed = service.feed.clone();
        let task = tokio::spawn(async move {
            run_reader(&feed, 0, || async {
                Err(ReaderFailure::Transient("Check the channel name."))
            })
            .await
        });
        tokio::time::sleep(Duration::from_secs(600)).await;
        let provider = &service.snapshot().await.providers[0];
        assert_eq!(provider.message, "Check the channel name.");
        assert_eq!(provider.state, "connecting");
        assert!(!task.is_finished());
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_network_does_not_use_up_the_tries_of_an_unreadable_page() {
        let service = Service::new();
        let reads = std::cell::Cell::new(0);
        run_reader(&service.feed, 1, || {
            reads.set(reads.get() + 1);
            let read = reads.get();
            async move {
                match read {
                    1..=5 => Err(ReaderFailure::Transient("The network is away.")),
                    6 | 7 => Err(ReaderFailure::Unreadable("YouTube changed.")),
                    _ => Ok(()),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(reads.get(), 8);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_after_a_good_connection_is_tried_again_but_a_spent_quota_is_not() {
        for last in [ReaderFailure::Quota, ReaderFailure::KeyRejected] {
            let service = Service::new();
            let feed = service.feed.clone();
            let reads = Arc::new(Mutex::new(Vec::new()));
            let seen = reads.clone();
            let task = tokio::spawn(async move {
                run_reader(&feed, 1, || {
                    let (feed, seen) = (feed.clone(), seen.clone());
                    async move {
                        let mut seen = seen.lock().await;
                        seen.push(tokio::time::Instant::now());
                        match seen.len() {
                            1 => {
                                status(&feed, 1, "connected", "Reading").await;
                                Err(ReaderFailure::Terminal("Refused."))
                            }
                            2 => Err(ReaderFailure::RateLimit),
                            _ => Err(last),
                        }
                    }
                })
                .await
            });
            tokio::time::sleep(Duration::from_secs(60)).await;
            let provider = service.snapshot().await.providers[1].clone();
            assert_eq!(
                (provider.state, provider.message.as_str()),
                ("error", "Refused."),
                "the reason stays while Mora waits"
            );
            let _ = tokio::time::timeout(Duration::from_secs(3600), task).await;
            let reads = reads.lock().await;
            assert_eq!(reads.len(), 3);
            assert!(reads.windows(2).all(|w| (w[1] - w[0]).as_secs() == 120));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_ended_channel_is_read_again_only_while_mora_is_on_air() {
        let service = Service::new();
        service.feed.lock().await.youtube_follow_channel = true;
        let feed = service.feed.clone();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        let task = tokio::spawn(async move {
            run_reader(&feed, 1, || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Err(ReaderFailure::Ended) }
            })
            .await
        });
        tokio::time::sleep(Duration::from_secs(3610)).await;
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        service
            .set_air(Air {
                since: Some(std::time::Instant::now()),
                ..Air::default()
            })
            .await;
        tokio::time::sleep(ENDED_RECHECK + Duration::from_secs(1)).await;
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        task.abort();
    }

    #[test]
    fn twitch_names_fall_back_to_the_login_and_escapes_decode_once() {
        assert_eq!(twitch_name("", "viewer_1"), "viewer_1");
        assert_eq!(twitch_name("Viewer\\s1", "viewer_1"), "Viewer 1");
        assert_eq!(irc_unescape(r"a\\sb\:c\n"), r"a\sb;c");
    }

    #[tokio::test]
    async fn quota_response_pauses_without_retrying_or_exposing_remote_text() {
        let service = Service::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            assert!(socket.read(&mut buf).await.unwrap() > 0);
            let body =
                r#"{"error":{"message":"remote-secret","errors":[{"reason":"quotaExceeded"}]}}"#;
            socket.write_all(format!("HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        });
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::new();
        run_reader(&service.feed, 1, || async {
            read_json(client.get(format!("http://{addr}")))
                .await
                .map(|_| ())
        })
        .await
        .unwrap();
        let p = &service.snapshot().await.providers[1];
        assert_eq!(p.state, "paused");
        assert!(p.message.contains("daily limit"));
        assert!(!p.message.contains("remote-secret"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn twitch_reconnect_maintenance_opens_a_new_session_and_keeps_reading() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for connection in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                for _ in 0..4 {
                    socket.next().await.unwrap().unwrap();
                }
                let text = if connection == 0 {
                    ":tmi.twitch.tv ROOMSTATE #fixture\r\n:tmi.twitch.tv RECONNECT\r\n"
                } else {
                    ":tmi.twitch.tv ROOMSTATE #fixture\r\n@id=after;display-name=Viewer :x!x@x PRIVMSG #fixture :after maintenance\r\n:tmi.twitch.tv NOTICE * :Login authentication failed\r\n"
                };
                socket.send(Message::Text(text.into())).await.unwrap();
            }
        });
        let service = Service::new();
        let arrived = async {
            while service.snapshot().await.messages.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = arrived => {}
                result = run_reader(&service.feed, 0, || {
                    twitch_at(&service.feed, "fixture", &endpoint)
                }) => panic!("the reader stopped: {result:?}"),
            }
        })
        .await
        .unwrap();
        assert_eq!(
            service.snapshot().await.messages[0].text,
            "after maintenance"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn delta_snapshots_reconcile_moderation_and_busy_sources_do_not_erase_dedup() {
        let service = Service::new();
        {
            let mut feed = service.feed.lock().await;
            feed.push("youtube", "slow-id", "user", "Viewer", "original");
        }
        let first = service.updates(None, true, "dock").await;
        {
            let mut feed = service.feed.lock().await;
            for n in 0..500 {
                feed.push("twitch", &n.to_string(), "u", "Viewer", "fast");
            }
            let before = feed.seq;
            feed.push("youtube", "slow-id", "user", "Viewer", "duplicate");
            assert_eq!(feed.seq, before);
        }
        let delta = service.updates(first.cursor, true, "dock").await;
        assert_eq!(delta.messages.len(), LIMIT);
        assert!(!delta.retained.unwrap().contains(&first.messages[0].seq));
        assert!(service
            .updates(delta.cursor, true, "dock")
            .await
            .messages
            .is_empty());
        let hidden = service.updates(delta.cursor, false, "dock").await;
        assert!(hidden.cursor.is_none());
        assert!(hidden.retained.is_none());
        assert!(hidden.messages.is_empty());
        service.disconnect("twitch").await.unwrap();
        assert!(service
            .updates(delta.cursor, true, "dock")
            .await
            .retained
            .unwrap()
            .is_empty());
    }

    fn input(source: &str, channel: &str, key: &str) -> Connect {
        Connect {
            source: source.into(),
            channel: channel.into(),
            video: String::new(),
            api_key: key.into(),
            mode: String::new(),
        }
    }
    async fn fixture_connect(service: &Service, input: Connect) -> Connect {
        let (tx, rx) = tokio::sync::oneshot::channel();
        service
            .connect_using(input, move |_slot, feed, input| async move {
                feed.lock().await.push(
                    &input.source,
                    "fixture",
                    "author",
                    "Viewer",
                    "fixture message",
                );
                tx.send(input).ok();
                std::future::pending::<Result<(), &'static str>>().await
            })
            .await
            .unwrap();
        rx.await.unwrap()
    }

    #[tokio::test]
    async fn chat_switch_off_keeps_keys_history_and_other_readers_and_reenable_reuses_them() {
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let service = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        fixture_connect(&service, input("twitch", "viewer", "")).await;
        fixture_connect(
            &service,
            input("youtube", "@creator", "youtube_fixture_key_123456789"),
        )
        .await;
        fixture_connect(
            &service,
            input("tiktok", "creator", "euler_fixture_key_123456789"),
        )
        .await;
        service
            .feed
            .lock()
            .await
            .push("youtube", "keep", "user", "Viewer", "retained history");
        for source in ["youtube", "tiktok"] {
            service.set_enabled(source, false).await.unwrap();
            let slot = index(source).unwrap();
            assert!(service.control.lock().await.tasks[slot].is_none());
            assert_eq!(service.snapshot().await.providers[slot].state, "disabled");
            assert!(
                service.control.lock().await.tasks[0].is_some(),
                "Twitch stays connected"
            );
            let resumed =
                fixture_connect(&service, service.reconnect_input(source).await.unwrap()).await;
            assert_eq!(
                resumed.api_key,
                if source == "youtube" {
                    "youtube_fixture_key_123456789"
                } else {
                    "euler_fixture_key_123456789"
                }
            );
            assert!(!service
                .feed
                .lock()
                .await
                .settings
                .disabled_sources
                .contains_key(source));
        }
        assert!(service
            .snapshot()
            .await
            .messages
            .iter()
            .any(|entry| entry.text == "retained history"));
        assert_eq!(
            store.value.lock().unwrap().as_deref(),
            Some("euler_fixture_key_123456789")
        );
        service.set_enabled("youtube", false).await.unwrap();
        service.control.lock().await.keys[1] = None;
        service.youtube_key.remove().unwrap();
        assert!(service
            .set_enabled("youtube", true)
            .await
            .unwrap_err()
            .contains("YouTube Data API key"));
        assert_eq!(service.snapshot().await.providers[1].state, "disabled");
        assert_eq!(
            service
                .feed
                .lock()
                .await
                .settings
                .disabled_sources
                .get("youtube"),
            Some(&true)
        );
        assert!(service.set_enabled("unsupported", false).await.is_err());
        service.disconnect("tiktok").await.unwrap();
        assert!(
            store.value.lock().unwrap().is_none(),
            "Remove still forgets the Euler key"
        );
        service.shutdown().await;
    }

    #[tokio::test]
    async fn disabled_chat_survives_restart_and_failed_off_save_keeps_the_reader() {
        let dir = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        let settings = dir.join("settings.json");
        let channels = dir.join("channels.json");
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let service = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        service.settings_at(settings.clone()).await;
        service.remember_at(channels.clone());
        fixture_connect(
            &service,
            input("tiktok", "creator", "euler_fixture_key_123456789"),
        )
        .await;
        let busy = crate::files::hold(&settings);
        assert!(service.set_enabled("tiktok", false).await.is_err());
        assert!(service.control.lock().await.tasks[2].is_some());
        assert_ne!(service.snapshot().await.providers[2].state, "disabled");
        drop(busy);
        service.set_enabled("tiktok", false).await.unwrap();
        // Older settings editors cannot re-enable a deliberately disabled connection.
        service
            .set_settings(settings::ChatSettings::default())
            .await
            .unwrap();
        let restarted = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        restarted.settings_at(settings.clone()).await;
        restarted.remember_at(channels.clone());
        assert!(restarted.resume_inputs().await.is_empty());
        assert_eq!(restarted.snapshot().await.providers[2].state, "disabled");
        assert_eq!(restarted.remembered()[2].as_deref(), Some("creator"));
        assert_eq!(
            store.value.lock().unwrap().as_deref(),
            Some("euler_fixture_key_123456789")
        );
        for path in [settings, channels] {
            assert!(!std::fs::read_to_string(&path)
                .unwrap()
                .contains("fixture_key"));
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn channels_survive_a_restart_without_their_keys() {
        let dir = std::env::temp_dir().join(format!(
            "mora-chat-channels-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = dir.join("chat-channels.json");
        let key = "tiktok_fixture_key_123456789";
        let first = Service::new();
        first.remember_at(path.clone());
        fixture_connect(&first, input("twitch", "https://twitch.tv/Streamer", "")).await;
        fixture_connect(&first, input("tiktok", "@creator", key)).await;
        fixture_connect(&first, input("kick", "kicker", "")).await;
        first.disconnect("kick").await.unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains(key));

        let second = Service::new();
        second.remember_at(path.clone());
        let remembered = second.updates(None, false, "dock").await.remembered;
        assert_eq!(remembered[0].as_deref(), Some("Streamer"));
        assert_eq!(remembered[2].as_deref(), Some("creator"));
        assert_eq!(remembered[3], None);
        let resumed = second.resumable().await;
        assert_eq!(
            resumed.len(),
            1,
            "only keyless chats reconnect by themselves"
        );
        assert_eq!(
            fixture_connect(&second, resumed.into_iter().next().unwrap())
                .await
                .channel,
            "Streamer"
        );
        assert!(!second.snapshot().await.providers[2].has_session_key);

        second.disconnect("twitch").await.unwrap();
        second.disconnect("tiktok").await.unwrap();
        let third = Service::new();
        third.remember_at(path);
        assert_eq!(third.remembered(), [None, None, None, None]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn tiktok_chat_key_resumes_securely_and_removal_forgets_it() {
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let first = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        fixture_connect(
            &first,
            input("tiktok", "@creator", "euler-persistent-sentinel"),
        )
        .await;
        assert_eq!(
            store.value.lock().unwrap().as_deref(),
            Some("euler-persistent-sentinel")
        );
        let second = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        second.remember(2, Some("creator".into())).unwrap();
        let inputs = second.resume_inputs().await;
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].source, "tiktok");
        assert_eq!(inputs[0].channel, "creator");
        fixture_connect(&second, inputs.into_iter().next().unwrap()).await;
        let public = serde_json::to_string(&second.updates(None, false, "dock").await).unwrap();
        assert!(!public.contains("euler-persistent-sentinel"));
        second.disconnect("tiktok").await.unwrap();
        assert!(store.value.lock().unwrap().is_none());
        assert!(second.resume_inputs().await.is_empty());
        assert!(second
            .connect_using(input("tiktok", "creator", ""), |_, _, _| async {
                panic!("removed key reused")
            })
            .await
            .is_err());
        first.disconnect("tiktok").await.unwrap();
    }

    #[tokio::test]
    async fn rejected_tiktok_key_is_withdrawn_and_the_working_key_kept() {
        async fn rejected(service: &Service, key: &str) {
            service
                .connect_using(input("tiktok", "creator", key), |_, _, _| async {
                    Err(tiktok::KEY_REJECTED)
                })
                .await
                .unwrap();
            for _ in 0..200 {
                if service.snapshot().await.providers[2].state == "error" {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("reader did not report the rejection");
        }
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let service = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        fixture_connect(&service, input("tiktok", "creator", "working-euler-key")).await;
        rejected(&service, "mistyped-euler-key").await;
        assert_eq!(
            store.value.lock().unwrap().as_deref(),
            Some("working-euler-key")
        );
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.providers[2].message, tiktok::KEY_REJECTED);
        assert!(snapshot.providers[2].has_session_key);
        // Replace without a key uses the restored key, not the rejected one in memory.
        let reused = fixture_connect(&service, input("tiktok", "creator", "")).await;
        assert_eq!(reused.api_key, "working-euler-key");
        service.disconnect("tiktok").await.unwrap();
        // A mistyped first key leaves nothing to resume after a restart.
        rejected(&service, "mistyped-euler-key").await;
        assert!(store.value.lock().unwrap().is_none());
        assert!(!service.snapshot().await.providers[2].has_session_key);
        assert!(service.resume_inputs().await.is_empty());
    }

    #[tokio::test]
    async fn tiktok_key_storage_failure_preserves_the_existing_reader() {
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let service = Service::with_stores(Arc::new(dock::MemoryStore::default()), store.clone());
        fixture_connect(&service, input("tiktok", "original", "original-euler-key")).await;
        store.fail.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(service
            .connect_using(
                input("tiktok", "replacement", "new-euler-key"),
                |_, _, _| async { panic!("failed storage replaced reader") }
            )
            .await
            .is_err());
        assert_eq!(
            service.snapshot().await.providers[2].channel.as_deref(),
            Some("original")
        );
        assert_eq!(
            service.control.lock().await.keys[2].as_deref(),
            Some("original-euler-key")
        );
        assert!(service.disconnect("tiktok").await.is_err());
        assert_eq!(
            service.snapshot().await.providers[2].channel.as_deref(),
            Some("original")
        );
        store
            .fail
            .store(false, std::sync::atomic::Ordering::Relaxed);
        service.disconnect("tiktok").await.unwrap();
    }

    #[tokio::test]
    async fn keyed_youtube_handle_keeps_its_kind_on_reenable_and_restart() {
        let dir = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        let path = dir.join("chat-channels.json");
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let mut first = Service::new();
        first.youtube_key = tiktok_key::Keys::new(store.clone());
        first.remember_at(path.clone());
        let entered = input("youtube", "@abcdefghijk", "youtube_fixture_key_123456");
        let original = fixture_connect(&first, entered).await;
        first.set_enabled("youtube", false).await.unwrap();
        let on = fixture_connect(&first, first.reconnect_input("youtube").await.unwrap()).await;
        first.shutdown().await;

        let mut restarted = Service::new();
        restarted.youtube_key = tiktok_key::Keys::new(store);
        restarted.remember_at(path);
        let restored =
            fixture_connect(&restarted, restarted.resume_inputs().await.pop().unwrap()).await;
        restarted.shutdown().await;
        std::fs::remove_dir_all(dir).unwrap();

        for connection in [original, on, restored] {
            assert_eq!(
                connection.channel, "abcdefghijk",
                "the reader must resolve the channel"
            );
            assert!(
                connection.video.is_empty(),
                "a channel must follow the next broadcast"
            );
        }
    }

    #[tokio::test]
    async fn keyless_youtube_video_identity_survives_restart_and_handles_stay_handles() {
        let dir = std::env::temp_dir().join(format!(
            "mora-keyless-video-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = dir.join("chat-channels.json");
        let first = Service::new();
        first.remember_at(path.clone());
        let mut video = input("youtube", "https://youtu.be/abcdefghijk", "");
        video.mode = "no_key".into();
        assert_eq!(fixture_connect(&first, video).await.video, "abcdefghijk");
        let second = Service::new();
        second.remember_at(path);
        second.feed.lock().await.settings.youtube_no_key = true;
        let resumed = fixture_connect(&second, second.resumable().await.pop().unwrap()).await;
        assert_eq!(resumed.video, "abcdefghijk");
        assert!(resumed.channel.is_empty());
        first.disconnect("youtube").await.unwrap();
        second.disconnect("youtube").await.unwrap();
        let mut handle = input("youtube", "abcdefghijk", "");
        handle.mode = "no_key".into();
        let connected = fixture_connect(&second, handle).await;
        assert_eq!(connected.channel, "@abcdefghijk");
        assert!(connected.video.is_empty());
        second.disconnect("youtube").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn live_add_replace_and_remove_leave_other_chats_and_overlay_running() {
        let service = Service::new();
        let overlay = service.overlay(true).await.unwrap();
        fixture_connect(&service, input("twitch", "https://twitch.tv/first", "")).await;
        let old = service.control.lock().await.tasks[0]
            .as_ref()
            .unwrap()
            .abort_handle();
        fixture_connect(&service, input("kick", "https://kick.com/other", "")).await;
        let other = service.control.lock().await.tasks[3]
            .as_ref()
            .unwrap()
            .abort_handle();
        assert!(!old.is_finished());
        assert!(service
            .connect_using(
                input("twitch", "https://evil.invalid/channel", ""),
                |_, _, _| async { panic!("invalid replacement cannot start a reader") }
            )
            .await
            .is_err());
        assert!(!old.is_finished());
        assert_eq!(
            service.snapshot().await.providers[0].channel.as_deref(),
            Some("first")
        );
        let replacement = fixture_connect(&service, input("twitch", "@second", "")).await;
        assert_eq!(replacement.channel, "second");
        assert!(old.is_finished());
        assert!(!other.is_finished());
        assert_eq!(service.snapshot().await.messages.len(), 2);
        service.disconnect("twitch").await.unwrap();
        assert!(!other.is_finished());
        assert_eq!(service.snapshot().await.messages.len(), 1);
        assert_eq!(service.snapshot().await.messages[0].source, "kick");
        assert_eq!(service.overlay(true).await.unwrap(), overlay);
        service.disconnect("kick").await.unwrap();
        service.overlay(false).await.unwrap();
    }

    #[tokio::test]
    async fn replacement_reuses_only_its_platform_key_and_remove_forgets_it() {
        let service = Service::new();
        let youtube_key = "youtube_fixture_key_123456789";
        let euler_key = "euler_fixture_key_123456789";
        fixture_connect(
            &service,
            input("youtube", "https://youtu.be/abcdefghijk", youtube_key),
        )
        .await;
        fixture_connect(&service, input("tiktok", "@creator", euler_key)).await;
        let replaced = fixture_connect(
            &service,
            input("youtube", "https://youtube.com/live/zyxwvutsrqp", ""),
        )
        .await;
        assert_eq!(replaced.api_key, youtube_key);
        assert_eq!(replaced.video, "zyxwvutsrqp");
        assert_eq!(
            service.control.lock().await.keys[2].as_deref(),
            Some(euler_key)
        );
        let snapshot = serde_json::to_string(&service.snapshot().await).unwrap();
        assert!(!snapshot.contains(youtube_key));
        assert!(!snapshot.contains(euler_key));
        assert!(service.snapshot().await.providers[1].has_session_key);
        service.disconnect("youtube").await.unwrap();
        assert!(service.control.lock().await.keys[1].is_none());
        assert!(!service.snapshot().await.providers[1].has_session_key);
        assert!(service
            .connect_using(
                input("youtube", "https://youtu.be/abcdefghijk", ""),
                |_, _, _| async { panic!("removed key cannot be reused") }
            )
            .await
            .is_err());
        service.disconnect("tiktok").await.unwrap();
    }

    #[tokio::test]
    async fn youtube_key_survives_restart_off_and_public_mode_but_remove_forgets_it() {
        let dir = std::env::temp_dir().join(streamshift_relay::gen_publish_token());
        let settings = dir.join("settings.json");
        let channels = dir.join("channels.json");
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let key = "youtube_persistent_sentinel_123456";
        let mut first = Service::new();
        first.youtube_key = tiktok_key::Keys::new(store.clone());
        first.settings_at(settings.clone()).await;
        first.remember_at(channels.clone());
        fixture_connect(
            &first,
            input("youtube", "https://youtu.be/abcdefghijk", key),
        )
        .await;
        first.shutdown().await;
        let mut second = Service::new();
        second.youtube_key = tiktok_key::Keys::new(store.clone());
        second.settings_at(settings.clone()).await;
        second.remember_at(channels.clone());
        let resumed = second.resume_inputs().await;
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].video, "abcdefghijk");
        assert!(
            resumed[0].api_key.is_empty(),
            "startup inputs do not copy the saved key"
        );
        assert_eq!(
            fixture_connect(&second, resumed.into_iter().next().unwrap())
                .await
                .api_key,
            key
        );
        second.set_enabled("youtube", false).await.unwrap();
        second.shutdown().await;
        let mut third = Service::new();
        third.youtube_key = tiktok_key::Keys::new(store.clone());
        third.settings_at(settings.clone()).await;
        third.remember_at(channels.clone());
        assert!(third.resume_inputs().await.is_empty());
        let provider = &third.snapshot().await.providers[1];
        assert_eq!(provider.state, "disabled");
        assert!(
            provider.has_session_key,
            "the switch can resume without opening the key editor"
        );
        assert!(third.secrets().await.iter().any(|secret| secret == key));
        for path in [settings, channels] {
            assert!(!std::fs::read_to_string(path).unwrap().contains(key));
        }
        let mut public = input("youtube", "@creator", "");
        public.mode = "no_key".into();
        fixture_connect(&third, public).await;
        assert_eq!(store.value.lock().unwrap().as_deref(), Some(key));
        assert!(third.secrets().await.iter().any(|secret| secret == key));
        let view = serde_json::to_string(&third.updates(None, false, "dock").await).unwrap();
        assert!(!view.contains(key));
        third.disconnect("youtube").await.unwrap();
        assert!(store.value.lock().unwrap().is_none());
        assert!(third.resume_inputs().await.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn youtube_vault_failures_preserve_the_working_reader_and_saved_key() {
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let mut service = Service::new();
        service.youtube_key = tiktok_key::Keys::new(store.clone());
        let key = "youtube_working_sentinel_123456";
        fixture_connect(&service, input("youtube", "@creator", key)).await;
        let old = service.control.lock().await.tasks[1]
            .as_ref()
            .unwrap()
            .abort_handle();
        store.fail.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(service
            .connect_using(
                input("youtube", "@replacement", "youtube_replacement_123456"),
                |_, _, _| async { panic!("failed save cannot replace the reader") }
            )
            .await
            .is_err());
        assert!(service.disconnect("youtube").await.is_err());
        assert!(!old.is_finished());
        assert_eq!(service.remembered()[1].as_deref(), Some("creator"));
        store
            .fail_load
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(service
            .connect_using(input("youtube", "@creator", ""), |_, _, _| async {
                panic!("failed read cannot use an in-memory stale key")
            })
            .await
            .is_err());
        assert!(!old.is_finished());
        let mut restarted = Service::new();
        restarted.youtube_key = tiktok_key::Keys::new(store.clone());
        restarted.remember(1, Some("@creator".into())).unwrap();
        assert!(restarted.resume_inputs().await.is_empty());
        assert_eq!(restarted.snapshot().await.providers[1].state, "error");
        assert_eq!(store.value.lock().unwrap().as_deref(), Some(key));
        store
            .fail
            .store(false, std::sync::atomic::Ordering::Relaxed);
        store
            .fail_load
            .store(false, std::sync::atomic::Ordering::Relaxed);
        service.disconnect("youtube").await.unwrap();
    }

    #[tokio::test]
    async fn youtube_rejected_replacement_restores_working_key_but_access_errors_keep_it() {
        let store = Arc::new(tiktok_key::MemoryStore::default());
        let mut service = Service::new();
        service.youtube_key = tiktok_key::Keys::new(store.clone());
        let working = "youtube_working_sentinel_123456";
        let replacement = "youtube_replacement_sentinel_123456";
        fixture_connect(&service, input("youtube", "@creator", working)).await;
        for (failure, expected) in [
            (ReaderFailure::KeyRejected, Some(working)),
            (ReaderFailure::Quota, Some(replacement)),
            (
                ReaderFailure::Terminal("YouTube refused access."),
                Some(replacement),
            ),
        ] {
            service
                .connect_using(
                    input("youtube", "@creator", replacement),
                    move |slot, feed, _| async move {
                        run_reader(&feed, slot, || async { Err(failure) }).await
                    },
                )
                .await
                .unwrap();
            let task = service.control.lock().await.tasks[1].take().unwrap();
            task.await.unwrap();
            assert_eq!(store.value.lock().unwrap().as_deref(), expected);
        }
        service.disconnect("youtube").await.unwrap();
        service
            .connect_using(
                input("youtube", "@creator", replacement),
                |slot, feed, _| async move {
                    run_reader(&feed, slot, || async { Err(ReaderFailure::KeyRejected) }).await
                },
            )
            .await
            .unwrap();
        service.control.lock().await.tasks[1]
            .take()
            .unwrap()
            .await
            .unwrap();
        assert!(store.value.lock().unwrap().is_none());
        assert!(!service.snapshot().await.providers[1].has_session_key);
    }
    #[tokio::test]
    async fn anonymous_irc_handshake_keepalive_and_moderation_over_a_fake_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            for prefix in [
                "CAP REQ :twitch.tv/tags twitch.tv/commands",
                "PASS SCHMOOPIIE",
                "NICK justinfan",
                "JOIN #fixture",
            ] {
                let frame = socket.next().await.unwrap().unwrap().into_text().unwrap();
                assert!(frame.starts_with(prefix));
                assert_eq!(frame.matches("\r\n").count(), 1);
            }
            socket.send(Message::Text("@room-id=1 :tmi.twitch.tv ROOMSTATE #fixture\r\n@id=1;display-name=Viewer :viewer!x@x PRIVMSG #fixture :please RECONNECT; NOTICE * :Login authentication failed\r\n@target-msg-id=1 :tmi.twitch.tv CLEARMSG #fixture :removed\r\nPING :tmi.twitch.tv\r\n".into())).await.unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap().into_text().unwrap(),
                "PONG :tmi.twitch.tv\r\n"
            );
            socket.close(None).await.unwrap();
        });
        let service = Service::new();
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
            .await
            .unwrap();
        assert!(tokio::time::timeout(
            Duration::from_secs(3),
            twitch_session(socket, &service.feed, "fixture")
        )
        .await
        .unwrap()
        .is_err());
        assert_eq!(service.snapshot().await.providers[0].state, "connected");
        assert!(service.snapshot().await.messages.is_empty());
        server.await.unwrap();
    }
    #[tokio::test]
    async fn overlay_is_opt_in_authenticated_read_only_and_revocable() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let service = Service::new();
        assert!(service.control.lock().await.server.is_none());
        let url = service.overlay(true).await.unwrap().unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
        assert_eq!(
            service.overlay(true).await.unwrap().as_deref(),
            Some(url.as_str())
        );
        let client = reqwest::Client::new();
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response
            .headers()
            .contains_key("access-control-allow-origin"));
        assert!(response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'"));
        assert_eq!(
            client
                .get(&url)
                .header("Host", "attacker.example")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let mut state_url = parsed.clone();
        state_url.set_path("/state");
        assert_eq!(
            client.get(state_url.clone()).send().await.unwrap().status(),
            200
        );
        {
            let mut feed = service.feed.lock().await;
            for i in 0..30 {
                feed.push("twitch", &i.to_string(), "reader", "Viewer", "message");
            }
        }
        state_url.query_pairs_mut().append_pair("limit", "9999");
        let page: Value = client
            .get(state_url.clone())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 7);
        assert_eq!(page["retained"].as_array().unwrap().len(), 7);
        state_url.query_pairs_mut().append_pair("after", "30");
        let delta: Value = client
            .get(state_url.clone())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(delta["messages"].as_array().unwrap().is_empty());
        assert_eq!(
            client
                .post(state_url.clone())
                .send()
                .await
                .unwrap()
                .status(),
            405
        );
        state_url.set_query(None);
        assert_eq!(client.get(state_url).send().await.unwrap().status(), 403);
        service.overlay(false).await.unwrap();
        assert!(client.get(url).send().await.is_err());
    }
    /// Viewers see the chat look; clearing the panel's browser data or editing a filter from an
    /// older copy of the settings must not change it, and it applies before the panel loads.
    #[tokio::test]
    async fn chat_look_survives_a_restart_and_stale_settings_edits() {
        let folder = std::env::temp_dir().join(format!(
            "mora-look-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = folder.join("chat-settings.json");
        let first = Service::new();
        first.settings_at(path.clone()).await;
        let fresh = first.look().await;
        let stale = first.feed.lock().await.settings.clone();
        first.presentation("original", "light").await.unwrap();
        first.dock_look("light").await.unwrap();
        first
            .set_settings(settings::ChatSettings {
                hide_bots: true,
                ..stale
            })
            .await
            .unwrap();
        let second = Service::new();
        second.settings_at(path).await;
        let look = second.look().await;
        let (names, bubbles, hide_bots) = {
            let feed = second.feed.lock().await;
            (feed.name_style, feed.bubble_look, feed.settings.hide_bots)
        };
        let dock = second.dock.look().await;
        let _ = std::fs::remove_dir_all(folder);
        assert!(
            fresh.name_style.is_none() && fresh.dock_look.is_none(),
            "unset until chosen"
        );
        assert_eq!(look.name_style.as_deref(), Some("original"));
        assert_eq!(look.dock_look.as_deref(), Some("light"));
        assert_eq!((names, bubbles, dock), ("original", "light", "light"));
        assert!(hide_bots, "the filter edit itself still applies");
    }
    #[tokio::test]
    async fn dedicated_overlay_links_use_separate_credentials_and_server_filters() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let service = Service::new();
        {
            let mut feed = service.feed.lock().await;
            feed.settings.follow_twitch_rules = true;
            feed.push(
                "twitch",
                "twitch-fixture",
                "viewer",
                "Viewer",
                "Twitch fixture",
            );
            feed.push(
                "tiktok",
                "tiktok-fixture",
                "viewer",
                "Viewer",
                "TikTok fixture",
            );
        }
        let general = reqwest::Url::parse(&service.overlay(true).await.unwrap().unwrap()).unwrap();
        let tiktok = reqwest::Url::parse(
            &service
                .overlay_link(true, Some("tiktok"))
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let client = reqwest::Client::new();
        for (link, source) in [(&general, "twitch"), (&tiktok, "tiktok")] {
            let mut state = link.join("state").unwrap();
            state.set_query(link.query());
            let update: Value = client
                .get(state)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let rows = update["messages"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["source"], source);
            assert!(update.get("providers").is_none());
        }
        let mut wrong = tiktok.join("state").unwrap();
        wrong.set_query(general.query());
        assert_eq!(client.get(wrong).send().await.unwrap().status(), 403);
        service.overlay(false).await.unwrap();
    }

    /// An OBS Browser source is pasted once. After Mora restarts the same link must answer
    /// again without the streamer touching anything.
    #[tokio::test]
    async fn chat_on_stream_keeps_its_link_and_comes_back_after_a_restart() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let folder = std::env::temp_dir().join(format!(
            "mora-overlay-{}",
            streamshift_relay::gen_publish_token()
        ));
        let settings_path = folder.join("settings.json");
        let store: Arc<dyn dock::TokenStore> = Arc::new(dock::MemoryStore::default());
        // Two free ports stand in for the fixed ones, so parallel tests cannot take them.
        let ports: Vec<u16> = {
            let a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            vec![
                a.local_addr().unwrap().port(),
                b.local_addr().unwrap().port(),
            ]
        };
        let mut first = Service::new();
        first.overlay_store = store.clone();
        first.overlay_ports = ports.clone();
        first.settings_at(settings_path.clone()).await;
        let url = first.overlay(true).await.unwrap().unwrap();
        assert_eq!(reqwest::Url::parse(&url).unwrap().port(), Some(ports[0]));
        // Process exit: the server stops but the saved choice stays on.
        let task = first.control.lock().await.server.take().unwrap();
        task.abort();
        let _ = task.await;
        drop(first);
        let mut second = Service::new();
        second.overlay_store = store.clone();
        second.overlay_ports = ports.clone();
        second.settings_at(settings_path.clone()).await;
        let occupied = std::net::TcpListener::bind(("127.0.0.1", ports[0])).unwrap();
        second.restore_overlay().await;
        assert!(!second.updates(None, false, "stream").await.overlay_enabled);
        assert!(second
            .updates(None, false, "stream")
            .await
            .overlay_error
            .is_some());
        drop(occupied);
        second.restore_overlay().await;
        let restored = second.control.lock().await.url.clone();
        let answered = reqwest::get(&url).await.map(|r| r.status().as_u16());
        let busy = crate::files::hold(&settings_path);
        assert_eq!(
            second.overlay(false).await.unwrap_err(),
            "Chat is still on stream. Mora could not save the change."
        );
        assert!(second.updates(None, false, "stream").await.overlay_enabled);
        drop(busy);
        second.overlay(false).await.unwrap();
        let mut third = Service::new();
        third.overlay_store = store;
        third.overlay_ports = ports;
        third.settings_at(settings_path).await;
        third.restore_overlay().await;
        let after_off = third.control.lock().await.url.clone();
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(
            restored.as_deref(),
            Some(url.as_str()),
            "the link must not change"
        );
        assert_eq!(
            answered.ok(),
            Some(200),
            "the old link must answer after restart"
        );
        assert!(after_off.is_none(), "a switched-off overlay must stay off");
    }
    #[tokio::test]
    async fn youtube_http_errors_are_bounded_and_never_echo_credentials_or_response_bodies() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (code, body, expected) in [
            (
                400,
                r#"{"error":{"message":"secret-fixture-key","errors":[{"reason":"keyInvalid"}]}}"#,
                "rejected the API key",
            ),
            (
                403,
                r#"{"error":{"details":[{"reason":"API_KEY_INVALID"}]}}"#,
                "rejected the API key",
            ),
            (
                403,
                r#"{"error":{"details":[{"reason":"API_KEY_SERVICE_BLOCKED"}]}}"#,
                "refused access",
            ),
            (
                403,
                r#"{"error":{"errors":[{"reason":"quotaExceeded"}]}}"#,
                "limit reached",
            ),
            (403, "secret-fixture-key", "refused access"),
            (
                403,
                r#"{"error":{"message":"secret-fixture-key","errors":[{"reason":"liveChatEnded"}]}}"#,
                "broadcast has ended",
            ),
            (
                403,
                r#"{"error":{"message":"liveChatEnded secret-fixture-key","errors":[{"reason":"forbidden"}]}}"#,
                "refused access",
            ),
            (429, "secret-fixture-key", "limit reached"),
            (200, "{", "unreadable"),
            (200, "{}", ""),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]);
                assert!(request
                    .to_ascii_lowercase()
                    .contains("x-goog-api-key: secret-fixture-key"));
                assert!(!request
                    .lines()
                    .next()
                    .unwrap()
                    .contains("secret-fixture-key"));
                socket.write_all(format!("HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap();
            let result = read_json(
                client
                    .get(format!("http://{addr}/"))
                    .header("X-Goog-Api-Key", "secret-fixture-key"),
            )
            .await;
            if expected.is_empty() {
                assert!(result.is_ok());
            } else {
                let failure = result.unwrap_err();
                let err = failure.message();
                assert!(err.contains(expected));
                assert!(!err.contains("secret-fixture-key"));
                let service = Service::new();
                let result = run_reader(&service.feed, 1, || async { Err(failure) }).await;
                if expected == "rejected the API key" {
                    assert_eq!(result, Err(YOUTUBE_KEY_REJECTED));
                    server.await.unwrap();
                    continue;
                }
                result.unwrap();
                assert_eq!(
                    service.snapshot().await.providers[1].state,
                    match expected {
                        "broadcast has ended" => "ended",
                        "limit reached" => "paused",
                        _ => "error",
                    }
                );
                if expected == "limit reached" {
                    assert!(service.snapshot().await.providers[1].limit.is_some());
                }
            }
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn youtube_channel_chat_follows_broadcasts_without_replaying_an_ended_video() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for mode in ["key", "no_key"] {
            let service = Service::new();
            let reads = Arc::new(AtomicUsize::new(0));
            let calls = reads.clone();
            service.set_broadcasting(true);
            service
                .connect_using(
                    Connect {
                        source: "youtube".into(),
                        channel: "@example_creator".into(),
                        video: String::new(),
                        api_key: "fixture-youtube-key-123456789".into(),
                        mode: mode.into(),
                    },
                    move |slot, feed, _| async move {
                        run_reader(&feed, slot, || {
                            let number = calls.fetch_add(1, Ordering::SeqCst);
                            let feed = feed.clone();
                            async move {
                                feed.lock().await.push(
                                    "youtube",
                                    &format!("broadcast-{number}"),
                                    "viewer",
                                    "Viewer",
                                    "A new broadcast message",
                                );
                                Err(ReaderFailure::Ended)
                            }
                        })
                        .await
                    },
                )
                .await
                .unwrap();
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1);
            assert_eq!(service.snapshot().await.providers[1].state, "ended");
            for _ in 0..5 {
                service.set_broadcasting(true);
                tokio::task::yield_now().await;
            }
            assert_eq!(
                reads.load(Ordering::SeqCst),
                1,
                "Status ticks must not reopen the completed broadcast"
            );
            service.set_broadcasting(false);
            service.set_broadcasting(true);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                reads.load(Ordering::SeqCst),
                2,
                "A new broadcast must read the channel again in {mode} mode"
            );
            let snapshot = service.snapshot().await;
            assert_eq!(snapshot.providers[1].state, "ended");
            assert_eq!(
                snapshot
                    .messages
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>(),
                ["broadcast-0", "broadcast-1"]
            );
            if mode == "key" {
                service.set_enabled("youtube", false).await.unwrap();
            } else {
                service.disconnect("youtube").await.unwrap();
            }
            service.set_broadcasting(false);
            service.set_broadcasting(true);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                reads.load(Ordering::SeqCst),
                2,
                "Off and Remove must cancel the waiting channel reader"
            );
            assert_eq!(
                service.snapshot().await.providers[1].state,
                if mode == "key" {
                    "disabled"
                } else {
                    "disconnected"
                }
            );
            service.shutdown().await;
        }
    }

    #[tokio::test]
    async fn youtube_explicit_video_stays_ended_across_new_broadcasts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for mode in ["key", "no_key"] {
            let service = Service::new();
            let reads = Arc::new(AtomicUsize::new(0));
            let calls = reads.clone();
            service
                .connect_using(
                    Connect {
                        source: "youtube".into(),
                        channel: String::new(),
                        video: "abcdefghijk".into(),
                        api_key: "fixture-youtube-key-123456789".into(),
                        mode: mode.into(),
                    },
                    move |slot, feed, _| async move {
                        run_reader(&feed, slot, || {
                            calls.fetch_add(1, Ordering::SeqCst);
                            async { Err(ReaderFailure::Ended) }
                        })
                        .await
                    },
                )
                .await
                .unwrap();
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            service.set_broadcasting(true);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1);
            assert_eq!(service.snapshot().await.providers[1].state, "ended");
            service.shutdown().await;
        }
    }

    #[tokio::test]
    async fn invalid_inputs_never_start_a_provider() {
        let service = Service::new();
        assert!(service
            .connect(Connect {
                source: "twitch".into(),
                channel: "x\r\nJOIN #other".into(),
                video: String::new(),
                api_key: String::new(),
                mode: String::new()
            })
            .await
            .is_err());
        assert!(service.disconnect("file:///secret").await.is_err());
        assert!(service
            .control
            .lock()
            .await
            .tasks
            .iter()
            .all(Option::is_none));
    }
    #[tokio::test]
    async fn bounded_feed_deduplicates_and_applies_moderation() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        for i in 0..400 {
            feed.push("twitch", &i.to_string(), "user", "<script>", "hello");
        }
        assert_eq!(feed.snapshot.messages.len(), LIMIT);
        feed.push("twitch", "399", "user", "name", "duplicate");
        assert_eq!(feed.seq, 400);
        irc_line(
            &mut feed,
            "@target-msg-id=399 :tmi.twitch.tv CLEARMSG #channel :hello",
            "channel",
        );
        assert!(!feed.snapshot.messages.iter().any(|m| m.id == "399"));
        irc_line(&mut feed, ":tmi.twitch.tv CLEARCHAT #channel", "channel");
        assert!(feed.snapshot.messages.is_empty());
    }
    #[tokio::test]
    async fn providers_merge_without_cross_source_id_collisions() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        irc_line(
            &mut feed,
            "@id=one;display-name=Viewer :viewer!viewer@host PRIVMSG #mora :Hello",
            "mora",
        );
        let page = serde_json::json!({"items":[{"id":"one","authorDetails":{"displayName":"Viewer"},"snippet":{"type":"textMessageEvent","displayMessage":"Hi"}}],"pollingIntervalMillis":17000});
        assert_eq!(apply_youtube_page(&mut feed, &page).unwrap(), 17000);
        assert_eq!(feed.snapshot.messages.len(), 2);
        assert_eq!(feed.snapshot.messages[1].source, "youtube");
        assert!(apply_youtube_page(&mut feed, &serde_json::json!({})).is_err());
    }
    #[tokio::test]
    async fn moderation_removes_only_the_target_author_and_does_not_replay_deleted_messages() {
        let service = Service::new();
        let mut feed = service.feed.lock().await;
        for source in ["twitch", "youtube"] {
            feed.push(source, "one", "banned", "Same display name", "remove me");
            feed.push(source, "two", "other", "Same display name", "keep me");
        }
        irc_line(
            &mut feed,
            "@target-user-id=banned :tmi.twitch.tv CLEARCHAT #channel :login",
            "channel",
        );
        assert_eq!(feed.snapshot.messages.len(), 3);
        assert!(feed
            .snapshot
            .messages
            .iter()
            .any(|m| m.source == "twitch" && m.id == "two"));
        let page = serde_json::json!({"items":[{"snippet":{"type":"userBannedEvent","userBannedDetails":{"bannedUserDetails":{"channelId":"banned"}}}}]});
        apply_youtube_page(&mut feed, &page).unwrap();
        assert_eq!(feed.snapshot.messages.len(), 2);
        for source in ["twitch", "youtube"] {
            feed.push(source, "one", "banned", "Same display name", "replayed");
        }
        assert_eq!(feed.snapshot.messages.len(), 2);
        irc_line(&mut feed, ":tmi.twitch.tv CLEARCHAT #channel", "channel");
        feed.push("twitch", "two", "other", "Same display name", "replayed");
        assert_eq!(feed.snapshot.messages.len(), 1);
        assert_eq!(feed.snapshot.messages[0].source, "youtube");
    }
    #[tokio::test]
    async fn session_chat_keys_are_included_in_secret_redactions() {
        let service = Service::new();
        {
            let mut control = service.control.lock().await;
            control.keys[1] = Some("YT_SECRET_SENTINEL".into());
            control.keys[2] = Some("TIKTOK_SECRET_SENTINEL".into());
        }
        let secrets = service.secrets().await;
        assert!(secrets.iter().any(|s| s == "YT_SECRET_SENTINEL"));
        assert!(secrets.iter().any(|s| s == "TIKTOK_SECRET_SENTINEL"));
        let scrubbed = crate::scrub("YT_SECRET_SENTINEL TIKTOK_SECRET_SENTINEL".into(), &secrets);
        assert!(!scrubbed.contains("SECRET_SENTINEL"));
    }
    /// Reads public chat from real channels through the production readers, with in-memory
    /// stores: nothing is saved and no sign-in is used. Channels come from MORA_LIVE_TWITCH,
    /// MORA_LIVE_KICK and MORA_LIVE_YOUTUBE (comma separated; YouTube uses no-key mode).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "Explicit live acceptance: reads public chat from MORA_LIVE_* channels over the internet"]
    async fn live_public_chat_reaches_the_feed() {
        assert_eq!(std::env::var("MORA_LIVE_CHAT").as_deref(), Ok("1"));
        let _ = rustls::crypto::ring::default_provider().install_default();
        // Optional: require a Twitch emote whose name starts with this prefix (a channel's
        // subscriber emotes, e.g. "ohzech") and load its image, waiting up to MORA_LIVE_SECS.
        let prefix = std::env::var("MORA_LIVE_EMOTE_PREFIX").unwrap_or_default();
        let window = Duration::from_secs(
            std::env::var("MORA_LIVE_SECS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(90),
        );
        let mut failed = Vec::new();
        for (source, var) in [
            ("twitch", "MORA_LIVE_TWITCH"),
            ("kick", "MORA_LIVE_KICK"),
            ("youtube", "MORA_LIVE_YOUTUBE"),
        ] {
            let list = std::env::var(var).unwrap_or_default();
            for channel in list.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                let service = Service::new();
                let started = std::time::Instant::now();
                let connect = service
                    .connect(Connect {
                        source: source.into(),
                        channel: channel.into(),
                        video: String::new(),
                        api_key: String::new(),
                        mode: if source == "youtube" {
                            "no_key".into()
                        } else {
                            String::new()
                        },
                    })
                    .await;
                let slot = index(source).unwrap();
                let (mut state, mut message, mut count, mut badges) =
                    (String::new(), String::new(), 0, 0);
                let mut providers = std::collections::BTreeMap::<String, usize>::new();
                let mut emote_status = Default::default();
                let mut names = std::collections::BTreeSet::new();
                let mut prefixed: Option<(String, Option<String>)> = None;
                while connect.is_ok() && started.elapsed() < window {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let update = service.updates(None, true, "stream").await;
                    state = update.providers[slot].state.into();
                    message = update.providers[slot].message.clone();
                    let mine: Vec<_> = update
                        .messages
                        .iter()
                        .filter(|m| m.source == source)
                        .collect();
                    count = mine.len();
                    badges = mine.iter().filter(|m| !m.badges.is_empty()).count();
                    providers.clear();
                    for part in mine
                        .iter()
                        .flat_map(|m| &m.parts)
                        .filter(|p| p.kind != "text")
                    {
                        *providers
                            .entry(part.provider.clone().unwrap_or_else(|| part.kind.into()))
                            .or_default() += 1;
                        if names.len() < 60 {
                            names.insert(format!(
                                "{}:{}",
                                part.provider.as_deref().unwrap_or(part.kind),
                                part.text
                            ));
                        }
                        if prefixed.is_none()
                            && !prefix.is_empty()
                            && source == "twitch"
                            && part.text.starts_with(&prefix)
                        {
                            prefixed = Some((part.text.clone(), part.key.clone()));
                        }
                    }
                    emote_status = update.emote_status.clone();
                    let want_prefix = !prefix.is_empty() && source == "twitch";
                    if state == "connected"
                        && count >= 5
                        && started.elapsed() > Duration::from_secs(30)
                        && !want_prefix
                    {
                        break;
                    }
                    if want_prefix && prefixed.is_some() {
                        break;
                    }
                }
                let prefixed_image = match &prefixed {
                    Some((_, Some(key))) => service.emote_image(key).await.map(|data| data.len()),
                    _ => None,
                };
                if !prefix.is_empty() && source == "twitch" {
                    eprintln!("LIVE {source} {channel}: prefixed emote {:?} image_data_url_bytes={prefixed_image:?}", prefixed.as_ref().map(|p| &p.0));
                }
                if std::env::var("MORA_LIVE_PRINT_EMOTES").as_deref() == Ok("1") {
                    eprintln!("LIVE {source} {channel}: emote names {names:?}");
                }
                service.shutdown().await;
                let ok = connect.is_ok()
                    && state == "connected"
                    && if !prefix.is_empty() && source == "twitch" {
                        prefixed_image.is_some()
                    } else {
                        count >= 3
                    };
                eprintln!(
                    "LIVE {source} {channel}: ok={ok} state={state} messages={count} with_badges={badges} emote_parts={providers:?} \
                     emote_status={emote_status:?} secs={} error={:?} status={message:?}",
                    started.elapsed().as_secs(),
                    connect.err()
                );
                if !ok {
                    failed.push(format!("{source}:{channel}"));
                }
            }
        }
        assert!(failed.is_empty(), "no live chat from {failed:?}");
    }
}
