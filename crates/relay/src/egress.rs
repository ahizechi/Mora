//! Multi-destination egress: one pump drains the delay engine, N writers publish.
//!
//! Mora can send the same delayed stream to several RTMP destinations at once (Twitch
//! *and* TikTok, say). The shape is deliberately simple:
//!
//! ```text
//!                     ┌── mpsc(768) ──▶ writer ──▶ Twitch
//! engine.poll() ─ pump ┤
//!                     └── mpsc(768) ──▶ writer ──▶ TikTok
//! ```
//!
//! * **One pump** is the only consumer of [`RelayEngine::poll`]. Two consumers would each
//!   see half the packets, so the engine stays single-reader and the fan-out happens on
//!   this side. The payload is converted to [`Bytes`] once and then reference-counted per
//!   destination - no per-destination copy.
//! * **Writers never block the pump.** Each queue is bounded and `try_send`-ed; a
//!   destination that cannot keep up drops packets and is re-primed from the next
//!   keyframe rather than being allowed to stall the others (or the engine).
//! * **Each destination owns its own wire timeline.** The engine's output DTS is shared,
//!   so every writer re-bases to its own first keyframe and enforces per-track monotonic
//!   output itself - a destination reconnecting must never disturb the
//!   others.
//! * **Splicing still only happens in the engine.** A writer only ever starts (or
//!   restarts) on an IDR keyframe and re-sends the AVC/AAC sequence headers first.

use crate::AbortOnDrop;
use anyhow::{bail, Context, Result};
use bytes::Bytes;
use rml_rtmp::handshake::{Handshake, HandshakeProcessResult, PeerType};
use rml_rtmp::sessions::{
    ClientSession, ClientSessionConfig, ClientSessionEvent, ClientSessionResult, PublishRequestType,
};
use rml_rtmp::time::RtmpTimestamp;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use streamshift_core::buffer::Track;
use streamshift_core::delay::{CatchUp, CATCH_UP_CEILING_MS};
use streamshift_core::engine::{OutPacket, PacketKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Mutex};

use crate::rtmp::{parse_rtmp_url, write_bytes, write_client_results, EgressTarget, Shared};
use crate::transport::{self, EgressStream};

/// Upper bound on simultaneous destinations. Each one is a full RTMP publish of the same
/// bitrate, so this is an upload-bandwidth guard as much as a memory one; it also keeps
/// the persisted destination list inside the Windows Credential Manager blob limit.
pub const MAX_TARGETS: usize = 8;

/// Per-destination queue depth (~107 packets/s at 60 fps + AAC: about 7.2 s).
/// Headroom beyond the 3 s deliberate-cut ceiling lets a 5 s in-flight send
/// finish before queue overflow; a wedged destination remains bounded.
const QUEUE_CAP: usize = 768;
/// Room for a Twitch destination's VOD track on top (~47 packets/s). `fan_out` still holds the
/// stream's own packets to [`QUEUE_CAP`], so a stream without that track behaves the same.
const QUEUE_CAP_WITH_VOD_TRACK: usize = QUEUE_CAP * 3 / 2;
/// Includes the in-flight send and conservatively charges keyframe header references.
/// At the supported rate this leaves over 20 s of payload room; the packet/time limits
/// normally recover a stalled destination first. Large frames cannot bypass the bound.
const QUEUE_BYTES: u64 = 16 * 1024 * 1024;

/// How often the pump drains the engine. Matches the old single-target pace tick.
const PUMP_TICK: Duration = Duration::from_millis(5);
/// Pump ticks between writer-liveness checks (~1 s).
const SUPERVISE_EVERY: u32 = 200;
/// Pump ticks between observability snapshots (~5 s). Emits the counters - delay,
/// buffered bytes, pump cadence, drop/eviction/splice tallies - so a live run is diagnosable
/// from the log without attaching a debugger. `Stats` carries no URL or key, so this is
/// inherently redaction-safe.
const STATS_EVERY: u32 = 1000;

/// Upper bounds, in ms, of the pump-tick interval histogram. The pump asks for
/// [`PUMP_TICK`], but Windows' default timer resolution is about 15.6 ms, and power
/// throttling of a minimised or background process can stretch it further. These buckets
/// tell those cases apart.
const CADENCE_BOUNDS_MS: [u64; 14] = [
    5,
    6,
    8,
    10,
    12,
    16,
    20,
    25,
    33,
    50,
    100,
    250,
    1000,
    u64::MAX,
];
/// A pump-tick interval longer than this is a late tick: output waited long enough for the
/// catch-up path to matter.
pub const LATE_TICK_MS: u64 = 50;

/// How regularly the pump actually ran while egress was live, measured as the interval
/// between consecutive ticks. Idle time (no broadcast, or no live destination) is never an
/// interval. Lock-free so the snapshot can read it without the pump's attention.
#[derive(Default)]
pub(crate) struct PumpCadence {
    buckets: [AtomicU64; CADENCE_BOUNDS_MS.len()],
    max_us: AtomicU64,
}

/// What [`PumpCadence`] has measured. Percentiles are bucket upper bounds, capped at the
/// longest interval seen; `late` counts intervals over [`LATE_TICK_MS`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CadenceSummary {
    pub ticks: u64,
    pub p50_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
    pub late: u64,
}

impl PumpCadence {
    pub(crate) fn record(&self, interval: Duration) {
        let us = interval.as_micros().min(u64::MAX as u128) as u64;
        let idx = CADENCE_BOUNDS_MS
            .iter()
            .position(|&ms| us <= ms.saturating_mul(1000))
            .unwrap_or(CADENCE_BOUNDS_MS.len() - 1);
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
    }

    /// Start a new broadcast's measurement.
    pub(crate) fn reset(&self) {
        for bucket in &self.buckets {
            bucket.store(0, Ordering::Relaxed);
        }
        self.max_us.store(0, Ordering::Relaxed);
    }

    pub(crate) fn summary(&self) -> CadenceSummary {
        let counts: Vec<u64> = self
            .buckets
            .iter()
            .map(|b| b.load(Ordering::Relaxed))
            .collect();
        let ticks: u64 = counts.iter().sum();
        let max_ms = self.max_us.load(Ordering::Relaxed).div_ceil(1000);
        let percentile = |pct: u64| {
            if ticks == 0 {
                return 0;
            }
            let mut seen = 0;
            for (count, bound) in counts.iter().zip(CADENCE_BOUNDS_MS) {
                seen += count;
                if seen * 100 >= ticks * pct {
                    return bound.min(max_ms);
                }
            }
            max_ms
        };
        let late = counts
            .iter()
            .zip(CADENCE_BOUNDS_MS)
            .filter(|(_, bound)| *bound > LATE_TICK_MS)
            .map(|(count, _)| count)
            .sum();
        CadenceSummary {
            ticks,
            p50_ms: percentile(50),
            p99_ms: percentile(99),
            max_ms,
            late,
        }
    }
}
/// Base backoff between destination connection attempts. Grows exponentially across
/// consecutive connect failures (see [`grow_backoff`]) and resets on a session that
/// actually went live or ended because OBS stopped.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Cap on the reconnect backoff. A persistently-unreachable destination (bad key, service
/// down) is retried at most this often instead of hammering it every second and spamming
/// the log.
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Backoff before respawning the pump after it dies. Bounded so a pump that panics
/// on every generation logs and retries at a steady, readable rate instead of
/// spinning a hot loop.
const PUMP_RESTART_DELAY: Duration = Duration::from_millis(500);
/// TCP connect + "did the server accept our publish" watchdog.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Application-level cap on a single steady-state media write. A destination whose TCP
/// window has stalled (connected but not draining) parks `write_all` indefinitely; without
/// this the writer never returns to its select loop to notice `stopped()`/OBS-stopped and
/// the row sits at `live` while the pump drops ~107 packets/s. On elapse we treat the
/// destination as failed and reconnect. Generous enough
/// (12 s ≈ 6 GOPs) that a brief hiccup does not trip it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(12);
/// A single write that has not finished after this long is reported as `stalled`. Display
/// only: the writer keeps waiting until [`WRITE_TIMEOUT`].
const STALL_SHOWN_AFTER: Duration = Duration::from_secs(3);
/// After a stall ended a session, the next one reads `retrying` until it has stayed up this
/// long. A service that still is not reading accepts the publish and then takes video until
/// the socket buffers fill, which would otherwise read as `live` on every reconnect.
const STALL_PROVEN_AFTER: Duration = Duration::from_secs(10);
/// How long a destination gets to send `deleteStream` and close before we abort it.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(2);
/// TCP keepalive: start probing after 15 s idle, then every 5 s. Detects a peer that has
/// gone silent at the OS layer as a backstop to [`WRITE_TIMEOUT`] (which only fires while
/// we have bytes to send). Windows honours the idle time and interval; the probe *count*
/// is not configurable there, so we do not set it.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(15);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

const ST_OFF: u8 = 0;
const ST_IDLE: u8 = 1;
const ST_CONNECTING: u8 = 2;
const ST_LIVE: u8 = 3;
const ST_RETRYING: u8 = 4;

fn state_str(state: u8) -> &'static str {
    match state {
        ST_IDLE => "idle",
        ST_CONNECTING => "connecting",
        ST_LIVE => "live",
        ST_RETRYING => "retrying",
        _ => "off",
    }
}

/// The streaming service an ingest host belongs to: `twitch`, `youtube`, `tiktok`, `kick` or
/// `custom`. Twitch and Kick share Amazon IVS: Twitch ingests are `ingest.global-contribute…`
/// or regional `<region>.contribute…`, while Kick hands each account its own
/// `<id>.global-contribute.live-video.net`. Derived from the host only, never the key.
pub fn service_for_host(host: &str) -> &'static str {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if let Some(sub) = h.strip_suffix(".global-contribute.live-video.net") {
        return if sub == "ingest" { "twitch" } else { "kick" };
    }
    if h.ends_with(".contribute.live-video.net") || h == "twitch.tv" || h.ends_with(".twitch.tv") {
        "twitch"
    } else if h.ends_with("youtube.com") {
        "youtube"
    } else if h.contains("tiktok") {
        "tiktok"
    } else if h == "kick.com" || h.ends_with(".kick.com") {
        "kick"
    } else {
        "custom"
    }
}

/// Whether the destination at `url` is sent OBS's Twitch VOD Track (see
/// [`TargetSpec::vod_track`]).
pub fn takes_vod_track(url: &str) -> bool {
    parse_rtmp_url(url).is_ok_and(|target| service_for_host(&target.host) == "twitch")
}

/// A friendly label for a destination, guessed from its ingest host - "TikTok" reads
/// better in a status row (and in a log line) than `push-rtmp-*.tiktokcdn.com`. Falls back
/// to the host itself for services we don't recognise. Never derived from the stream key.
pub fn suggest_name(host: &str) -> String {
    match service_for_host(host) {
        "twitch" => return "Twitch".into(),
        "youtube" => return "YouTube".into(),
        "tiktok" => return "TikTok".into(),
        "kick" => return "Kick".into(),
        _ => {}
    }
    let h = host.to_ascii_lowercase();
    for (needle, label) in [
        ("twitch", "Twitch"),
        ("tiktok", "TikTok"),
        ("youtube", "YouTube"),
        ("facebook", "Facebook"),
        ("kick.com", "Kick"),
        ("trovo", "Trovo"),
        ("restream", "Restream"),
    ] {
        if h.contains(needle) {
            return label.to_string();
        }
    }
    host.to_string()
}

/// Which input a destination receives: the landscape feed or the vertical one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Landscape,
    Vertical,
}

/// A destination as configured by the operator. `url` carries the stream key, so this
/// type never leaves the backend and never reaches a log (see the manual `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub orientation: Orientation,
    /// Stable configuration identity, independent of endpoint, label and writer lifetime.
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    /// Send OBS's Twitch VOD Track too. Only Twitch reads it: YouTube reports an error for a
    /// second audio track, and no other service documents one.
    pub vod_track: bool,
}

impl std::fmt::Debug for TargetSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TargetSpec")
            .field("name", &self.name)
            .field("url", &crate::redact_key(&self.url))
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// What the UI is allowed to see about a destination. Deliberately **no URL and no key**:
/// the host is enough to identify a row.
#[derive(Debug, Clone)]
pub struct TargetSnapshot {
    pub id: u64,
    pub destination_id: String,
    pub name: String,
    pub host: String,
    pub state: &'static str,
    pub enabled: bool,
    pub error: Option<String>,
    pub dropped: u64,
    /// Units this destination received but did not send because it was re-starting on a
    /// keyframe after a drop or a catch-up skip.
    pub skipped: u64,
    /// Times this destination fell more than [`CATCH_UP_CEILING_MS`] behind and skipped
    /// ahead to a keyframe instead of catching up.
    pub catch_up_skips: u64,
}

/// What a destination failed to deliver during this broadcast.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Losses {
    /// Packets the pump could not queue (the destination's queue was full or closed).
    pub dropped: u64,
    /// Received units not sent while re-starting on a keyframe.
    pub skipped: u64,
    /// Deliberate skips ahead after falling too far behind.
    pub catch_up_skips: u64,
}

impl Losses {
    pub(crate) fn add(self, other: Losses) -> Losses {
        Losses {
            dropped: self.dropped.saturating_add(other.dropped),
            skipped: self.skipped.saturating_add(other.skipped),
            catch_up_skips: self.catch_up_skips.saturating_add(other.catch_up_skips),
        }
    }

    fn is_zero(&self) -> bool {
        *self == Losses::default()
    }
}

/// One unit of already-delayed output on its way to every live destination.
#[derive(Clone)]
pub(crate) struct WireUnit {
    track: Track,
    dts: i64,
    payload: Bytes,
    is_key: bool,
    /// Captured when this keyframe left the pump, before another OBS epoch can
    /// replace the cache while a slow destination still has this unit queued.
    headers: Option<Arc<HeaderPair>>,
}

impl WireUnit {
    fn from_packet(packet: OutPacket, cache: &HeaderCache) -> Self {
        let payload = Bytes::from(packet.payload);
        match packet.kind {
            PacketKind::VideoSeqHeader => cache.put(Track::Video, payload.clone()),
            PacketKind::AudioSeqHeader => cache.put(packet.track, payload.clone()),
            _ => {}
        }
        let is_key = packet.kind == PacketKind::Media
            && packet.track == Track::Video
            && payload.first().is_some_and(|b| b >> 4 == 1);
        Self {
            track: packet.track,
            dts: packet.dts,
            payload,
            is_key,
            headers: is_key.then(|| cache.get()),
        }
    }
}

/// Sentinel for `TargetStatus::gap`: no pending drop to re-prime past. A real hole carries
/// the source DTS of a dropped packet, which is always `>= 0`, so `i64::MIN` can never
/// collide with a genuine position.
const NO_GAP: i64 = i64::MIN;

/// Shared, lock-light status for one destination: written by its writer, read by the
/// pump (hot path) and by the UI snapshot.
#[derive(Debug)]
struct TargetStatus {
    /// This destination is sent the VOD track ([`TargetSpec::vod_track`]).
    vod_track: bool,
    pending: AtomicU64,
    /// How many of `pending` are the VOD track's.
    pending_vod: AtomicU64,
    pending_bytes: AtomicU64,
    newest_queued_dts: AtomicI64,
    activity: Option<Arc<tokio::sync::Notify>>,
    state: AtomicU8,
    dropped: AtomicU64,
    skipped: AtomicU64,
    catch_up_skips: AtomicU64,
    /// The source DTS of the *last* packet the pump had to drop for this destination, or
    /// [`NO_GAP`] when there is nothing to re-prime past. The writer must skip everything up
    /// to this position - backlog GOPs included - and re-arm only on the first keyframe
    /// at/after it, instead of re-priming on a stale backlog keyframe whose GOP runs
    /// straight into the hole. The pump records the *max* dropped DTS (`fetch_max`)
    /// so several drops collapse to the furthest resume point.
    gap: AtomicI64,
    stop: AtomicBool,
    error: std::sync::Mutex<Option<String>>,
    progress: std::sync::Mutex<WriteProgress>,
}

/// What the snapshot needs to tell a destination that is taking video from one that only
/// accepted the publish. Read by [`TargetStatus::shown_state`] alone; delivery ignores it.
#[derive(Debug, Default)]
struct WriteProgress {
    /// When the write now in the socket began; `None` between writes.
    writing_since: Option<tokio::time::Instant>,
    /// The last session ended because its write stalled.
    stalled: bool,
    /// Set when a publish is accepted after a stall: until when it still has to prove itself.
    proving_until: Option<tokio::time::Instant>,
}

/// Marks a socket write as in progress until dropped, including when it is cancelled.
struct WriteMark<'a>(&'a TargetStatus);
impl Drop for WriteMark<'_> {
    fn drop(&mut self) {
        self.0.progress().writing_since = None;
    }
}

impl Default for TargetStatus {
    fn default() -> Self {
        Self {
            vod_track: false,
            pending: AtomicU64::new(0),
            pending_vod: AtomicU64::new(0),
            pending_bytes: AtomicU64::new(0),
            newest_queued_dts: AtomicI64::new(NO_GAP),
            activity: None,
            state: AtomicU8::new(ST_OFF),
            dropped: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            catch_up_skips: AtomicU64::new(0),
            gap: AtomicI64::new(NO_GAP),
            stop: AtomicBool::new(false),
            error: std::sync::Mutex::new(None),
            progress: std::sync::Mutex::new(WriteProgress::default()),
        }
    }
}

/// Counts a queued packet until its send finishes, including cancellation/unwind.
struct QueuedUnit {
    unit: WireUnit,
    status: Arc<TargetStatus>,
    charged_bytes: u64,
    /// Queue admission time; elapsed time alone also includes process scheduling pauses.
    queued_at: tokio::time::Instant,
}
impl QueuedUnit {
    fn new(unit: WireUnit, status: &Arc<TargetStatus>) -> Option<Self> {
        let charged_bytes = unit.payload.len() as u64
            + unit.headers.as_ref().map_or(0, |headers| {
                headers.video.as_ref().map_or(0, |data| data.len() as u64)
                    + headers.audio.as_ref().map_or(0, |data| data.len() as u64)
                    + headers
                        .vod_audio
                        .as_ref()
                        .map_or(0, |data| data.len() as u64)
                    + headers.metadata.as_ref().map_or(0, |metadata| {
                        std::mem::size_of::<rml_rtmp::sessions::StreamMetadata>() as u64
                            + metadata
                                .encoder
                                .as_ref()
                                .map_or(0, |text| text.len() as u64)
                    })
            });
        // A compare-exchange loop rather than `fetch_update`, which newer stable Rust deprecates.
        let mut bytes = status.pending_bytes.load(Ordering::Relaxed);
        loop {
            let total = bytes
                .checked_add(charged_bytes)
                .filter(|total| *total <= QUEUE_BYTES)?;
            match status.pending_bytes.compare_exchange_weak(
                bytes,
                total,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => bytes = current,
            }
        }
        status.pending.fetch_add(1, Ordering::Relaxed);
        if unit.track == Track::VodAudio {
            status.pending_vod.fetch_add(1, Ordering::Relaxed);
        }
        status
            .newest_queued_dts
            .fetch_max(unit.dts, Ordering::Relaxed);
        Some(Self {
            unit,
            status: status.clone(),
            charged_bytes,
            queued_at: tokio::time::Instant::now(),
        })
    }
}
impl std::ops::Deref for QueuedUnit {
    type Target = WireUnit;
    fn deref(&self) -> &WireUnit {
        &self.unit
    }
}
impl Drop for QueuedUnit {
    fn drop(&mut self) {
        self.status
            .pending_bytes
            .fetch_sub(self.charged_bytes, Ordering::Relaxed);
        self.status.pending.fetch_sub(1, Ordering::Relaxed);
        if self.unit.track == Track::VodAudio {
            self.status.pending_vod.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl TargetStatus {
    fn set_state(&self, state: u8) {
        if self.state.swap(state, Ordering::Relaxed) != state {
            if let Some(activity) = &self.activity {
                activity.notify_waiters();
            }
        }
    }
    fn state(&self) -> u8 {
        self.state.load(Ordering::Relaxed)
    }
    fn is_live(&self) -> bool {
        self.state() == ST_LIVE
    }
    fn progress(&self) -> std::sync::MutexGuard<'_, WriteProgress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn begin_write(&self) -> WriteMark<'_> {
        self.progress().writing_since = Some(tokio::time::Instant::now());
        WriteMark(self)
    }
    fn accepted(&self) {
        let mut progress = self.progress();
        progress.proving_until = std::mem::take(&mut progress.stalled)
            .then(|| tokio::time::Instant::now() + STALL_PROVEN_AFTER);
    }
    /// The state to show the operator. It differs from [`Self::state`] only while the writer
    /// is live but nothing is getting through.
    fn shown_state(&self) -> &'static str {
        let state = self.state();
        if state == ST_LIVE {
            let progress = self.progress();
            if progress
                .writing_since
                .is_some_and(|since| since.elapsed() >= STALL_SHOWN_AFTER)
            {
                return "stalled";
            }
            if progress
                .proving_until
                .is_some_and(|until| tokio::time::Instant::now() < until)
            {
                return state_str(ST_RETRYING);
            }
        }
        state_str(state)
    }
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// Never poison-panic: this runs inside the only OBS→Twitch path.
    fn set_error(&self, msg: Option<String>) {
        let mut slot = self.error.lock().unwrap_or_else(|e| e.into_inner());
        *slot = msg;
    }
    fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn losses(&self) -> Losses {
        Losses {
            dropped: self.dropped.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            catch_up_skips: self.catch_up_skips.load(Ordering::Relaxed),
        }
    }
}

/// Produce the only error string allowed to leave a destination writer. Most transport/library
/// errors contain no credentials, but an RTMP server controls rejection text and can deliberately
/// echo the publish key. Scrub at the shared log/UI sink as a final backstop even though the known
/// remote-description event is also mapped to a fixed message at its source.
fn operator_safe_target_error(error: &anyhow::Error, stream_key: &str) -> String {
    let rendered = error.to_string();
    if stream_key.is_empty() {
        rendered
    } else {
        rendered.replace(stream_key, "<redacted>")
    }
}

/// The relay's TikTok key rejection. The desktop app derives its `key_rejected` flag from this
/// constant, so the wording can change without breaking the Fix key recovery.
pub const TIKTOK_KEY_REJECTED: &str = "TikTok rejected the key. Paste this stream's key.";

fn publish_rejection(host: &str, code: &str) -> Option<&'static str> {
    match code {
        "NetStream.Publish.BadName" | "NetStream.Publish.Denied" | "NetStream.Publish.Rejected" => {
            Some(if service_for_host(host) == "tiktok" {
                TIKTOK_KEY_REJECTED
            } else {
                "destination rejected the publish request"
            })
        }
        "NetStream.Publish.Failed" => Some("destination could not start publishing"),
        _ => None,
    }
}

fn report_target_failure(
    status: &TargetStatus,
    host: &str,
    stream_key: &str,
    backoff: Duration,
    error: &anyhow::Error,
) {
    let safe_error = operator_safe_target_error(error, stream_key);
    tracing::warn!(
        host = %host,
        error = %safe_error,
        backoff_ms = backoff.as_millis() as u64,
        "destination disconnected; retrying"
    );
    status.set_error(Some(safe_error));
}

/// Last AVC/AAC sequence headers seen from the engine, so a destination that connects
/// (or re-primes) mid-stream can be decoded without waiting for the next splice.
#[derive(Default)]
struct HeaderCache(std::sync::Mutex<HeaderState>);

#[derive(Default)]
struct HeaderState {
    headers: HeaderPair,
    metadata_pending: bool,
}

#[derive(Default, Clone)]
struct HeaderPair {
    video: Option<Bytes>,
    audio: Option<Bytes>,
    vod_audio: Option<Bytes>,
    metadata: Option<Arc<rml_rtmp::sessions::StreamMetadata>>,
}

impl HeaderCache {
    fn put(&self, track: Track, payload: Bytes) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match track {
            Track::Video => {
                // Engine metadata precedes sequence headers. An epoch without it must
                // not inherit the previous epoch's dimensions or encoder identity.
                if !slot.metadata_pending {
                    slot.headers.metadata = None;
                }
                slot.metadata_pending = false;
                // The VOD track is optional: a publish without it must not inherit its header.
                slot.headers.vod_audio = None;
                slot.headers.video = Some(payload);
            }
            Track::Audio => slot.headers.audio = Some(payload),
            Track::VodAudio => slot.headers.vod_audio = Some(payload),
        }
    }
    fn get(&self) -> Arc<HeaderPair> {
        Arc::new(
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .headers
                .clone(),
        )
    }
    fn put_metadata(&self, payload: &[u8]) {
        let metadata = crate::metadata::decode(payload).ok().map(Arc::new);
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.headers.metadata = metadata;
        slot.metadata_pending = true;
    }
}

struct Target {
    id: u64,
    spec: TargetSpec,
    host: String,
    egress: EgressTarget,
    status: Arc<TargetStatus>,
    /// `None` for a disabled destination (no writer task exists).
    tx: Option<mpsc::Sender<QueuedUnit>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Target {
    /// Same live connection: identical ingest endpoint (scheme/host/port/app/key) and the
    /// same enabled state. The display `name` is deliberately excluded - a rename must not
    /// drop the connection - and so is the raw URL string, since two spellings of one
    /// endpoint (e.g. an explicit `:1935`) parse to the same target and shouldn't force a
    /// reconnect. The **scheme is part of the identity** though: switching a destination
    /// between `rtmp://` and `rtmps://` is a different wire protocol on a different port,
    /// so it must reconnect rather than keep the existing socket.
    fn matches_connection(&self, egress: &EgressTarget, enabled: bool) -> bool {
        self.spec.enabled == enabled && self.egress.same_endpoint(egress)
    }

    /// Ask the writer to end its publish cleanly and hand back its task so the caller can
    /// decide how long to wait. Dropping the sender is what the writer sees as "stop".
    fn begin_stop(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        self.status.request_stop();
        self.status.set_state(ST_OFF);
        self.tx = None;
        self.task.take()
    }
}

/// Give a stopping writer a moment to send `deleteStream`, then abort it. Without the
/// abort a wedged socket would leak the task for the life of the process.
fn spawn_reaper(mut task: tokio::task::JoinHandle<()>) {
    tokio::spawn(async move {
        if tokio::time::timeout(STOP_GRACE, &mut task).await.is_err() {
            task.abort();
        }
    });
}

/// The set of destinations the relay is currently publishing to.
pub struct EgressPool {
    shared: Arc<Shared>,
    targets: Mutex<Vec<Target>>,
    headers: HeaderCache,
    next_id: AtomicU64,
    /// Losses (drops and skips) belonging to writers this broadcast has already **retired**,
    /// keyed by the stable destination id (`spec.id`).
    ///
    /// A [`TargetStatus`] belongs to one writer, and the writer is thrown away whenever the
    /// endpoint is edited, the destination is switched off and on again, or `supervise`
    /// restarts a task that died. Its counters go with it. Left there, an ordinary
    /// destination edit silently erases the only on-screen evidence that a broadcast ever
    /// lost anything - which is exactly the false all-clear this screen exists to prevent.
    ///
    /// So the count lives here instead, where the writer lifecycle cannot reach it. The **id**
    /// is the key because it is the stable logical identity of a destination: the name, URL,
    /// enabled flag and writer task can all change under it.
    ///
    /// Reset by `reset_broadcast` while input admission is held. Broadcast retains
    /// any losses belonging to another input that is still airing.
    ///
    /// A `std::sync::Mutex`, not tokio's: every critical section is a map lookup with no
    /// await inside, and keeping it sync means it can be taken while the async `targets`
    /// lock is held without introducing an async lock-ordering rule.
    retired: StdMutex<HashMap<String, Losses>>,
}

impl EgressPool {
    /// Whether the writer currently behind destination `index` still exists, however the pool
    /// has replaced it since: the writer task owns the last reference to its status.
    #[cfg(test)]
    pub(crate) async fn writer_probe(&self, index: usize) -> impl Fn() -> bool {
        let status = Arc::downgrade(&self.targets.lock().await[index].status);
        move || status.strong_count() > 0
    }

    #[cfg(test)]
    pub(crate) async fn block_writer_for_shutdown(&self, exited: Arc<AtomicU64>) {
        self.set_targets(vec![TargetSpec {
            orientation: self.shared.orientation,
            id: "shutdown-fixture".into(),
            name: "shutdown fixture".into(),
            url: "rtmp://127.0.0.1:9/app/fixture".into(),
            enabled: false,
            vod_track: false,
        }])
        .await
        .unwrap();
        let (ready, started) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            struct Exit(Arc<AtomicU64>);
            impl Drop for Exit {
                fn drop(&mut self) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            let _exit = Exit(exited);
            let _ = ready.send(());
            std::future::pending::<()>().await;
        });
        self.targets.lock().await[0].task = Some(task);
        started.await.unwrap();
    }
    /// Called under Shared's input gate before a new publisher is accepted.
    pub(crate) async fn reset_broadcast(&self) {
        let mut targets = self.targets.lock().await;
        for target in targets.iter_mut() {
            if let Some(task) = target.begin_stop() {
                task.abort();
                let _ = task.await;
            }
        }
        *self.headers.0.lock().unwrap_or_else(|e| e.into_inner()) = HeaderState::default();
        self.retired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        for target in targets.iter_mut() {
            let mut fresh = self.spawn_target(target.spec.clone(), target.egress.clone());
            fresh.id = target.id;
            *target = fresh;
        }
    }

    pub(crate) fn new(shared: Arc<Shared>) -> Arc<Self> {
        Arc::new(EgressPool {
            shared,
            targets: Mutex::new(Vec::new()),
            headers: HeaderCache::default(),
            next_id: AtomicU64::new(1),
            retired: StdMutex::new(HashMap::new()),
        })
    }

    /// Bank a retiring writer's losses before its status is discarded.
    ///
    /// Called from every path that replaces a `TargetStatus`: reconciliation (endpoint edit,
    /// disable/re-enable, removal) and `supervise`'s restart of a writer that died.
    fn retire_losses(&self, t: &Target) {
        let losses = t.status.losses();
        if losses.is_zero() {
            return;
        }
        let mut ledger = self.retired.lock().expect("retired-loss ledger mutex");
        let banked = ledger.entry(t.spec.id.clone()).or_default();
        *banked = banked.add(losses);
    }

    /// Everything this destination has lost during this broadcast: what earlier writers
    /// lost plus what the current one has.
    fn losses_for(&self, t: &Target) -> Losses {
        let retired = self
            .retired
            .lock()
            .expect("retired-loss ledger mutex")
            .get(&t.spec.id)
            .copied()
            .unwrap_or_default();
        retired.add(t.status.losses())
    }

    /// Everything this **broadcast** has lost, across every destination - including ones
    /// that have since been removed from the list entirely.
    ///
    /// The Health verdict consumes this rather than summing the visible rows, because a row
    /// can disappear (removed, or filtered out for being disabled) while the packets it lost
    /// remain a true fact about the broadcast the user is still running.
    pub async fn session_losses(&self) -> Losses {
        let live = self
            .targets
            .lock()
            .await
            .iter()
            .fold(Losses::default(), |sum, t| sum.add(t.status.losses()));
        let retired = self
            .retired
            .lock()
            .expect("retired-loss ledger mutex")
            .values()
            .fold(Losses::default(), |sum, l| sum.add(*l));
        retired.add(live)
    }

    /// Declaratively reconcile the destination list.
    ///
    /// Destinations whose connection is unchanged (same host/app/key and enabled flag) keep
    /// their live connection - editing destination #3 must not interrupt #1, and *renaming*
    /// a destination must not reconnect it. Every URL is validated *before* anything is
    /// touched, so a typo cannot tear down a working broadcast.
    pub async fn set_targets(&self, specs: Vec<TargetSpec>) -> Result<()> {
        if specs.len() > MAX_TARGETS {
            bail!("at most {MAX_TARGETS} destinations are supported");
        }
        let mut parsed = Vec::with_capacity(specs.len());
        for spec in &specs {
            if spec.id.is_empty() || specs.iter().filter(|s| s.id == spec.id).count() != 1 {
                bail!("destination identity is missing or duplicated");
            }
            if spec.name.trim().is_empty() {
                bail!("every destination needs a name");
            }
            parsed.push(
                parse_rtmp_url(&spec.url)
                    .with_context(|| format!("destination \"{}\"", spec.name))?,
            );
        }

        let mut guard = self.targets.lock().await;
        let mut old = std::mem::take(&mut *guard);
        let mut next = Vec::with_capacity(specs.len());
        for (spec, egress) in specs.into_iter().zip(parsed) {
            match old
                .iter()
                .position(|t| t.spec.id == spec.id && t.matches_connection(&egress, spec.enabled))
            {
                // Same connection: keep the live writer and just adopt the new display name
                // (and URL spelling). The running task's own log label stays as it was until
                // it next restarts - cosmetic, and worth not dropping a broadcast to rename.
                Some(pos) => {
                    let mut reused = old.remove(pos);
                    reused.spec = spec;
                    next.push(reused);
                }
                None => {
                    // Replaced rather than reused: if a writer for this id is being
                    // retired in the same pass, its losses are banked below with the rest of
                    // `old`, so the fresh status starting at zero loses nothing.
                    next.push(self.spawn_target(spec, egress))
                }
            }
        }
        for mut stale in old {
            // Bank before stopping. These are the writers reconciliation is discarding -
            // endpoint edits, disable/re-enable, and outright removals all land here.
            self.retire_losses(&stale);
            tracing::info!(
                destination_id = stale.id,
                "destination removed; ending publish"
            );
            if let Some(task) = stale.begin_stop() {
                spawn_reaper(task);
            }
        }
        *guard = next;
        Ok(())
    }

    fn spawn_target(&self, spec: TargetSpec, egress: EgressTarget) -> Target {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let host = egress.host.clone();
        let status = Arc::new(TargetStatus {
            vod_track: spec.vod_track,
            activity: Some(self.shared.activity.clone()),
            ..TargetStatus::default()
        });
        if !spec.enabled {
            return Target {
                id,
                spec,
                host,
                egress,
                status,
                tx: None,
                task: None,
            };
        }
        let (tx, rx) = mpsc::channel(if spec.vod_track {
            QUEUE_CAP_WITH_VOD_TRACK
        } else {
            QUEUE_CAP
        });
        let task = tokio::spawn(run_target_loop(
            self.shared.clone(),
            egress.clone(),
            spec.name.clone(),
            status.clone(),
            rx,
        ));
        Target {
            id,
            spec,
            host,
            egress,
            status,
            tx: Some(tx),
            task: Some(task),
        }
    }

    /// True while at least one destination is publishing. The pump only drains the engine
    /// when this holds - with nowhere to send, output would just be thrown away.
    pub(crate) async fn any_live(&self) -> bool {
        self.targets.lock().await.iter().any(|t| t.status.is_live())
    }

    /// How many destinations are currently publishing. Used for telemetry only.
    pub(crate) async fn live_count(&self) -> usize {
        self.targets
            .lock()
            .await
            .iter()
            .filter(|t| t.status.is_live())
            .count()
    }

    /// Hand one output unit to every live destination. Never blocks and never awaits a
    /// writer: a slow destination degrades itself, not the broadcast.
    pub(crate) async fn fan_out(&self, unit: &WireUnit) {
        let targets = self.targets.lock().await;
        for t in targets.iter() {
            // Only feed a destination that is actually publishing. Queueing for a
            // disconnected writer would fill its channel with stale packets and report
            // backpressure that never happened.
            if !t.status.is_live() {
                continue;
            }
            if unit.track == Track::VodAudio && !t.status.vod_track {
                continue;
            }
            let Some(tx) = t.tx.as_ref() else { continue };
            let vod = t.status.pending_vod.load(Ordering::Relaxed) as usize;
            let full = unit.track != Track::VodAudio
                && tx.max_capacity() - tx.capacity() >= QUEUE_CAP + vod;
            if full
                || QueuedUnit::new(unit.clone(), &t.status)
                    .is_none_or(|queued| tx.try_send(queued).is_err())
            {
                // Byte/packet budget full, or closed (writer died; the supervisor will
                // respawn it). Either way this destination now has a hole at `unit.dts`.
                // Record the *furthest* drop so the writer re-primes past the whole burst,
                // not just the first dropped packet.
                t.status.dropped.fetch_add(1, Ordering::Relaxed);
                t.status.gap.fetch_max(unit.dts, Ordering::Relaxed);
            }
        }
    }

    async fn queues_drained(&self) -> bool {
        self.targets.lock().await.iter().all(|target| {
            !target.status.is_live() || target.status.pending.load(Ordering::Relaxed) == 0
        })
    }

    /// Restart any writer whose task ended without being asked to (i.e. it panicked).
    /// A malformed-input panic must cost one destination, not the process.
    pub(crate) async fn supervise(&self) {
        let mut guard = self.targets.lock().await;
        for slot in guard.iter_mut() {
            let died = slot.spec.enabled
                && !slot.status.stopped()
                && slot.task.as_ref().is_some_and(|t| t.is_finished());
            if !died {
                continue;
            }
            tracing::error!(
                destination_id = slot.id,
                "destination writer stopped unexpectedly; restarting it"
            );
            // The replacement gets a fresh status, so bank what the dead writer lost first.
            // A panicking writer is exactly when packets go missing, and it would otherwise
            // be the one case where the evidence is destroyed by the recovery.
            self.retire_losses(slot);
            let mut fresh = self.spawn_target(slot.spec.clone(), slot.egress.clone());
            fresh.id = slot.id; // keep the row identity the UI is showing
            fresh
                .status
                .set_error(Some("Stream fault - reconnecting.".to_string()));
            *slot = fresh;
        }
    }

    /// What the UI may see. Contains no URL and no stream key.
    pub async fn snapshots(&self) -> Vec<TargetSnapshot> {
        self.targets
            .lock()
            .await
            .iter()
            .map(|t| {
                let losses = self.losses_for(t);
                TargetSnapshot {
                    id: t.id,
                    destination_id: t.spec.id.clone(),
                    name: t.spec.name.clone(),
                    host: t.host.clone(),
                    state: t.status.shown_state(),
                    enabled: t.spec.enabled,
                    error: t.status.error(),
                    dropped: losses.dropped,
                    skipped: losses.skipped,
                    catch_up_skips: losses.catch_up_skips,
                }
            })
            .collect()
    }

    /// End every publish cleanly, bounded by a single shared deadline so shutting down
    /// N destinations costs one grace period, not N.
    pub(crate) async fn shutdown(&self) {
        let mut targets = std::mem::take(&mut *self.targets.lock().await);
        let mut tasks = Vec::new();
        for t in targets.iter_mut() {
            if let Some(task) = t.begin_stop() {
                tasks.push(task);
            }
        }
        let deadline = Instant::now() + STOP_GRACE;
        for mut task in tasks {
            let left = deadline.saturating_duration_since(Instant::now());
            if tokio::time::timeout(left, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// The single engine reader: drains due output and fans it out to every live destination.
///
/// The relay is the sole OBS→services path, so this task must never silently die:
/// it runs the real work as a child task and, if that child *panics*, isolates the fault -
/// flips egress dark, raises a generic operator banner, backs off, and respawns - rather
/// than letting one bad packet end egress for the whole broadcast.
pub(crate) fn spawn_pump(
    shared: Arc<Shared>,
    pool: Arc<EgressPool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            // Run one pump generation as a child task so a panic surfaces here as a
            // JoinError instead of unwinding this supervisor. The guard makes the child
            // abort-on-drop, so aborting *this* task on shutdown also stops the child.
            let mut child = AbortOnDrop(tokio::spawn(pump_loop(shared.clone(), pool.clone())));
            match (&mut child.0).await {
                // The pump loops forever; a clean return means a deliberate internal stop.
                Ok(()) => return,
                // The child was aborted - only the guard does that, on shutdown. Done.
                Err(e) if e.is_cancelled() => return,
                Err(e) => {
                    // A panic inside the pump. tokio Mutexes do not poison, so the engine
                    // lock is already released; recover the egress path. Keep the panic
                    // payload out of tracing too: it can carry a URL or key.
                    // set_egress_live(true) on the
                    // next live destination auto-clears this banner.
                    tracing::error!(panicked = e.is_panic(), "egress pump task died; restarting");
                    shared.set_egress_live(false).await;
                    shared.set_error("Egress interrupted - restarting.").await;
                    drop(child);
                    tokio::time::sleep(PUMP_RESTART_DELAY).await;
                }
            }
        }
    })
}

/// One generation of the engine reader. Runs until aborted; only unwinds on a panic,
/// which the supervisor in [`spawn_pump`] catches via the child's `JoinHandle`.
async fn pump_loop(shared: Arc<Shared>, pool: Arc<EgressPool>) {
    {
        let mut tick = tokio::time::interval(PUMP_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks: u32 = 0;
        let mut was_live = false;
        // When the previous live tick fired. Cleared whenever the pump idles - every idle
        // stretch passes through the not-live branch at the top of the loop - so the time
        // spent with nothing to send is never measured as a slow tick.
        let mut last_tick: Option<tokio::time::Instant> = None;
        loop {
            let changed = shared.activity.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let active = shared.is_active().await;
            if active {
                shared.refresh_opening_arming().await;
            }
            if !active || !pool.any_live().await {
                last_tick = None;
                if was_live {
                    was_live = false;
                    shared.set_egress_live(false).await;
                }
                if active {
                    // An unused input can hold a full warm ring without ever airing it.
                    // After OBS stops there is no tail to preserve unless a destination
                    // is enabled. Do not confuse this with enabled outputs reconnecting.
                    // Admission -> targets matches the live pump's lock order and keeps
                    // a newly enabled destination from racing the buffer reset.
                    let finished = {
                        let _input = shared.input_gate.lock().await;
                        let targets = pool.targets.lock().await;
                        if !targets.iter().any(|target| target.spec.enabled) {
                            shared.finish_unused_drain().await;
                        }
                        !shared.is_active().await
                    };
                    if finished {
                        tick.reset();
                        continue;
                    }
                    // A broadcast with no live outputs still needs low-frequency
                    // fault supervision; no 5 ms media polling runs in this state. A drain
                    // with every destination down still ends at its deadline.
                    tokio::select! { _=&mut changed=>{},_=tokio::time::sleep(Duration::from_secs(1))=>{
                        pool.supervise().await;
                        let _input = shared.input_gate.lock().await;
                        shared.check_drain(false).await;
                    } }
                } else {
                    changed.await;
                }
                tick.reset();
                continue;
            }
            tick.tick().await;
            // Measure when the tick actually ran: `tick()` returns the scheduled deadline,
            // which hides exactly the lateness this is for.
            let fired = tokio::time::Instant::now();
            if let Some(previous) = last_tick.replace(fired) {
                shared
                    .cadence
                    .record(fired.saturating_duration_since(previous));
            }
            shared.pump_wakeups.fetch_add(1, Ordering::Relaxed);
            let _input = shared.input_gate.lock().await;
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(SUPERVISE_EVERY) {
                pool.supervise().await;
            }

            let live = shared.is_active().await && pool.any_live().await;
            if live != was_live {
                was_live = live;
                shared.set_egress_live(live).await;
                if live {
                    // First destination of a new egress generation. Re-seat the read
                    // pointer on a keyframe and reset the pacer so we resume at 1×
                    // instead of burst-flushing everything buffered while we were dark.
                    // Safe before the first keyframe too: the engine simply has
                    // nothing to seek to yet and starts on its own.
                    shared.engine.lock().await.on_reconnect();
                }
            }
            if !live {
                continue;
            }

            let now = shared.now_ms();
            if !shared.opening_hold_ready().await {
                continue;
            }
            let draining = shared.is_draining().await;
            let (out, stats, drained) = {
                let mut eng = shared.engine.lock().await;
                let target_before = eng.target_delay_ms();
                let out = eng.poll(now);
                shared.log_lowered_delay(target_before, &eng);
                let drained = draining && eng.drained();
                // Snapshot under the same lock we already hold, only when it is time to log,
                // so a live run costs one extra read every ~5 s and none otherwise.
                let stats = ticks.is_multiple_of(STATS_EVERY).then(|| eng.stats());
                (out, stats, drained)
            };
            if let Some(s) = stats {
                let destinations = pool.live_count().await;
                let cadence = shared.cadence.summary();
                let connected = shared.is_obs().await;
                tracing::info!(
                    input = ?shared.orientation,
                    connected,
                    delay_ms = s.current_delay_ms,
                    reachable_delay_ms = s.reachable_delay_ms,
                    buffered_bytes = s.buffered_bytes,
                    emitted = s.emitted,
                    correction_ppm = s.correction_ppm,
                    behind_ms = s.behind_ms,
                    timing_resets = s.timing_resets,
                    timing_reset_ms = s.timing_reset_ms,
                    monotonic_corrections = s.monotonic_corrections,
                    residual_ms = s.residual_ms,
                    splices = s.splices,
                    splice_resyncs = s.splice_resyncs,
                    forced_cuts = s.forced_cuts,
                    evicted_gops = s.evicted_gops,
                    header_resends = s.header_resends,
                    tick_p50_ms = cadence.p50_ms,
                    tick_p99_ms = cadence.p99_ms,
                    tick_max_ms = cadence.max_ms,
                    late_ticks = cadence.late,
                    destinations,
                    "egress telemetry"
                );
            }
            for p in out {
                if p.kind == PacketKind::Metadata {
                    pool.headers.put_metadata(&p.payload);
                    continue;
                }
                // One move into a refcounted payload and one header snapshot per IDR;
                // every destination shares both across its bounded queue.
                let unit = WireUnit::from_packet(p, &pool.headers);
                pool.fan_out(&unit).await;
            }
            if draining {
                // Only after the last packet was handed to the destinations: they flush their
                // queues before ending the publish.
                shared
                    .check_drain(drained && pool.queues_drained().await)
                    .await;
            }
        }
    }
}

/// Why one destination session ended.
enum SessionEnd {
    /// OBS stopped publishing: end the broadcast, then wait for it to come back.
    ObsStopped,
    /// The pool asked us to stop (destination removed, or relay shutting down).
    Stopped,
}

/// Double the reconnect backoff, capped at [`BACKOFF_MAX`]. The caller resets to
/// [`RETRY_DELAY`] when a session did real work; this only escalates across back-to-back
/// connect failures.
fn grow_backoff(cur: Duration) -> Duration {
    cur.saturating_mul(2).min(BACKOFF_MAX)
}

/// Apply ±20% jitter to a backoff so several destinations dropping at the same instant do
/// not reconnect in lockstep (which would recreate the synchronized load that dropped them).
/// `seed` is advanced by a cheap xorshift - no crypto quality needed, only spread - and kept
/// off the wall clock so the result stays deterministic and unit-testable.
fn with_jitter(base: Duration, seed: &mut u64) -> Duration {
    let mut x = *seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *seed = x;
    let base_ms = base.as_millis() as u64;
    let span = base_ms / 5; // 20%
    if span == 0 {
        return base;
    }
    let delta = (x % (span * 2 + 1)) as i64 - span as i64;
    Duration::from_millis((base_ms as i64 + delta).max(0) as u64)
}

/// A per-destination, non-zero jitter seed derived from its identity, so each destination's
/// jitter sequence differs (xorshift needs a non-zero seed).
fn jitter_seed(host: &str, name: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    host.hash(&mut h);
    name.hash(&mut h);
    h.finish() | 1
}

/// One destination for the life of the relay: wait for OBS, connect, publish, retry.
async fn run_target_loop(
    shared: Arc<Shared>,
    egress: EgressTarget,
    name: String,
    status: Arc<TargetStatus>,
    mut rx: mpsc::Receiver<QueuedUnit>,
) {
    let mut backoff = RETRY_DELAY;
    let connector = transport::Connector::new();
    let mut seed = jitter_seed(&egress.host, &name);
    'outer: loop {
        if status.stopped() {
            break;
        }
        // Egress follows the broadcast: hold a destination connection only while one is
        // active (OBS publishing, or its delayed tail airing) and its output is about to
        // start, so a long delay does not hold an idle publish open, and the broadcast ends
        // everywhere once its tail has aired.
        status.set_state(ST_IDLE);
        loop {
            let changed = shared.activity.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if shared.egress_wanted().await {
                break;
            }
            if status.stopped() {
                break 'outer;
            }
            changed.await;
        }
        if status.stopped() {
            break;
        }

        status.set_state(ST_CONNECTING);
        let result = run_target_session(&shared, &egress, &status, &mut rx, &connector).await;
        // Read this before we overwrite the state below: a session that reached ST_LIVE did
        // real work, so its drop is transient and earns a prompt (base) reconnect. Only
        // back-to-back connect failures escalate the delay.
        let went_live = status.state() == ST_LIVE;
        match result {
            Ok(SessionEnd::Stopped) => break,
            Ok(SessionEnd::ObsStopped) => {
                status.set_error(None);
                tracing::info!(host = %egress.host, "destination closed (OBS stopped)");
                backoff = RETRY_DELAY;
                continue;
            }
            Err(e) => {
                if went_live {
                    backoff = RETRY_DELAY;
                }
                report_target_failure(&status, &egress.host, &egress.key, backoff, &e);
            }
        }
        if status.stopped() {
            break;
        }
        status.set_state(ST_RETRYING);
        tokio::time::sleep(with_jitter(backoff, &mut seed)).await;
        // Escalate only when a connect attempt failed without ever going live; otherwise
        // reset so the next attempt is prompt.
        backoff = if !went_live {
            grow_backoff(backoff)
        } else {
            RETRY_DELAY
        };
    }
    status.set_state(ST_OFF);
}

/// Tune a freshly-connected egress socket. Both settings are best-effort: a failure here
/// costs latency or slower dead-peer detection, never correctness, so we log and continue
/// rather than fail the connection.
///
/// * **`TCP_NODELAY`** - the relay writes small RTMP chunks at 1× pace; Nagle would coalesce
///   them and add up to ~200 ms of jitter to the wire timeline.
/// * **Keepalive** - probe an idle peer so a half-dead connection is detected in seconds
///   instead of relying on the OS default (~2 h on Windows).
fn configure_egress_socket(stream: &TcpStream, host: &str) {
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!(host = %host, error = %e, "could not set TCP_NODELAY on egress socket");
    }
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&keepalive) {
        tracing::debug!(host = %host, error = %e, "could not enable TCP keepalive on egress socket");
    }
}

/// Start one destination's RTMP client session: the session plus the messages to send
/// once the handshake completes, ending with `connect`. `connect` carries `tcUrl`
/// (`rtmp[s]://host:port/app`, the form OBS's librtmp sends): some ingests route or
/// authorise on it, and TikTok's closed the connection straight after a `connect` without
/// it. It never contains the stream key, which travels only in `publish`.
fn open_client_session(target: &EgressTarget) -> Result<(ClientSession, Vec<ClientSessionResult>)> {
    let scheme = if target.tls { "rtmps" } else { "rtmp" };
    let mut config = ClientSessionConfig::new();
    config.tc_url = Some(format!(
        "{scheme}://{}:{}/{}",
        target.host, target.port, target.app
    ));
    let (mut session, mut opening) = ClientSession::new(config)?;
    opening.push(session.request_connection(target.app.clone())?);
    Ok((session, opening))
}

/// One connection lifecycle for one destination: connect, handshake, publish, write.
async fn run_target_session(
    shared: &Arc<Shared>,
    target: &EgressTarget,
    status: &Arc<TargetStatus>,
    rx: &mut mpsc::Receiver<QueuedUnit>,
    connector: &transport::Connector,
) -> Result<SessionEnd> {
    // One deadline for the whole "get to a usable connection" phase - TCP connect, the TLS
    // handshake for an rtmps:// destination, and the RTMP handshake. Each of those can be
    // stalled by a peer that answers and then says nothing, and a destination stuck in
    // `connecting` never reaches the backoff path that would retry it.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut stream = connector
        .connect(target, deadline, |tcp| {
            configure_egress_socket(tcp, &target.host)
        })
        .await?;
    tracing::info!(
        host = %target.host, tls = stream.is_tls(),
        "destination connected; starting handshake"
    );

    let mut buf = [0u8; 8192];
    let leftover = tokio::time::timeout_at(deadline.into(), async {
        let mut hs = Handshake::new(PeerType::Client);
        let c0c1 = hs.generate_outbound_p0_and_p1()?;
        write_bytes(&mut stream, &c0c1).await?;
        loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                bail!("closed during handshake");
            }
            match hs.process_bytes(&buf[..n])? {
                HandshakeProcessResult::InProgress { response_bytes } => {
                    write_bytes(&mut stream, &response_bytes).await?;
                }
                HandshakeProcessResult::Completed {
                    response_bytes,
                    remaining_bytes,
                } => {
                    write_bytes(&mut stream, &response_bytes).await?;
                    return anyhow::Ok(remaining_bytes);
                }
            }
        }
    })
    .await
    .with_context(|| format!("RTMP handshake with {} timed out", target.host))??;

    let (mut session, opening) = open_client_session(target)?;
    write_client_results(&mut stream, opening).await?;
    if !leftover.is_empty() {
        let r = session.handle_input(&leftover)?;
        write_client_results(&mut stream, r).await?;
    }

    let opened = Instant::now();
    let mut publishing = false;
    // Per-destination wire timeline. The engine's output DTS is shared across
    // destinations, so it is only a *source* clock here; this rebases it to this
    // destination's own strictly-non-decreasing wire timeline.
    let mut timeline = WireTimeline::new();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            // Socket readable: drive the client session state machine.
            read = stream.read(&mut buf) => {
                let n = read?;
                if n == 0 { bail!("closed by peer"); }
                for r in session.handle_input(&buf[..n])? {
                    match r {
                        ClientSessionResult::OutboundResponse(p) => write_bytes(&mut stream, &p.bytes).await?,
                        ClientSessionResult::RaisedEvent(ev) => match ev {
                            ClientSessionEvent::ConnectionRequestAccepted => {
                                let res = session.request_publishing(target.key.clone(), PublishRequestType::Live)?;
                                write_client_results(&mut stream, vec![res]).await?;
                            }
                            ClientSessionEvent::PublishRequestAccepted => {
                                publishing = true;
                                timeline.reset();
                                // Anything queued before this session existed belongs to a
                                // previous connection's timeline: drop it.
                                while rx.try_recv().is_ok() {}
                                status.gap.store(NO_GAP, Ordering::Relaxed);
                                status.set_error(None);
                                status.accepted();
                                status.set_state(ST_LIVE);
                                // Forward OBS's onMetaData so the broadcast reports the
                                // right resolution/fps/bitrate/codecs. Clone into a local
                                // first: an `if let` scrutinee holds its temporary (the
                                // metadata guard) across the block, so inlining the lock
                                // would pin the shared metadata mutex across the network
                                // write below and stall ingest / other destinations.
                                let md = shared.metadata.lock().await.clone();
                                if let Some(md) = md {
                                    if let Ok(r) = session.publish_metadata(&md) {
                                        write_client_results(&mut stream, vec![r]).await?;
                                    }
                                }
                                tracing::info!(host = %target.host, "destination accepted publish; sending media");
                            }
                            ClientSessionEvent::ConnectionRequestRejected { description: _ } => {
                                // The description is controlled by the destination. Never surface
                                // it: a hostile/custom RTMP server can echo the stream key, which
                                // would otherwise be copied verbatim into logs and TargetSnapshot.
                                bail!("destination rejected the connection request");
                            }
                            ClientSessionEvent::UnhandleableOnStatusCode { code } => {
                                if let Some(message) = publish_rejection(&target.host, &code) { bail!(message); }
                            }
                            ClientSessionEvent::UnknownTransactionResultReceived { transaction_id: 0.0, additional_values, .. } => {
                                // Some servers reject publish with an uncorrelated `_error`
                                // instead of onStatus. Read only its allowlisted code, never
                                // the untrusted description (which can echo a service key).
                                let code = additional_values.into_iter().next()
                                    .and_then(|value| value.get_object_properties())
                                    .and_then(|mut fields| fields.remove("code"))
                                    .and_then(|value| value.get_string());
                                if let Some(message) = code.as_deref().and_then(|code| publish_rejection(&target.host, code)) {
                                    bail!(message);
                                }
                            }
                            _ => {}
                        },
                        ClientSessionResult::UnhandleableMessageReceived(_) => {}
                    }
                }
            }
            // Delayed output for this destination.
            unit = rx.recv() => {
                let Some(unit) = unit else {
                    // Our sender was dropped: this destination is being removed, or the
                    // relay is shutting down. End the publish cleanly.
                    end_publish(&mut stream, &mut session, publishing).await;
                    return Ok(SessionEnd::Stopped);
                };
                if !publishing { continue; }
                // Cap the write: a stalled TCP window would otherwise park `write_all` here
                // forever, and this arm blocking starves the tick arm below that watches for
                // stop/OBS-stopped. On elapse, fail the session so `run_target_loop`
                // reconnects - this destination only, never the pump or the others.
                match tokio::time::timeout(
                    WRITE_TIMEOUT,
                    write_unit(&mut stream, &mut session, status, &unit, &mut timeline),
                ).await {
                    Ok(r) => r?,
                    Err(_) => {
                        status.progress().stalled = true;
                        bail!(
                            "destination {} stalled: no write progress in {}s",
                            target.host,
                            WRITE_TIMEOUT.as_secs()
                        )
                    }
                }
            }
            _ = tick.tick() => {
                if status.stopped() {
                    end_publish(&mut stream, &mut session, publishing).await;
                    return Ok(SessionEnd::Stopped);
                }
                // If OBS has stopped, END the publish gracefully: send an RTMP
                // `deleteStream` (via `stop_publishing`), flush it, then shut the socket
                // down. Without this we just drop the TCP connection and the service
                // freezes on the last frame for its whole disconnect grace period
                // instead of ending the broadcast promptly.
                if !shared.egress_wanted().await {
                    tracing::info!(host = %target.host, "broadcast ended or output postponed - ending publish gracefully");
                    if publishing {
                        flush_queued(&mut stream, &mut session, status, rx, &mut timeline).await;
                    }
                    end_publish(&mut stream, &mut session, publishing).await;
                    return Ok(SessionEnd::ObsStopped);
                }
                if !publishing && opened.elapsed() > CONNECT_TIMEOUT {
                    bail!("no publish confirmation from {}", target.host);
                }
            }
        }
    }
}

/// Write what the pump already queued for this destination - the last packets of a drained
/// tail - before the publish ends. Bounded: a stalled destination cannot hold the end up.
async fn flush_queued(
    stream: &mut EgressStream,
    session: &mut ClientSession,
    status: &Arc<TargetStatus>,
    rx: &mut mpsc::Receiver<QueuedUnit>,
    timeline: &mut WireTimeline,
) {
    let flush = async {
        while let Ok(unit) = rx.try_recv() {
            if write_unit(stream, session, status, &unit, timeline)
                .await
                .is_err()
            {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(FLUSH_TIMEOUT, flush).await;
}

/// Longest the final queue flush may take when a broadcast ends.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Per-destination wire-DTS timeline.
///
/// Every destination is handed the *same* source DTS from the engine, so each writer must
/// convert it into its own strictly-non-decreasing wire timeline: anchored **once** to the
/// first keyframe of the current publish, and - after the pump drops a GOP for a slow
/// destination - re-primed from a *later* keyframe **without ever moving backwards**. The
/// re-prime keeps `base` and `last_out`, so the wire DTS simply steps forward over the
/// dropped span (a forward gap, which ingests tolerate) instead of rewinding to zero (a
/// backward jump, which desyncs A/V or drops the session).
///
/// Pacing is the engine's job: units reach this queue at 1x, and the writer sends each one
/// as it arrives. A writer only paces itself after its own sends were slow and units waited
/// in its queue - it then repays that backlog at no more than [`CATCH_UP_RATE_PPM`], and
/// It skips to a keyframe only when both its queue wait and accumulated media exceed
/// [`CATCH_UP_CEILING_MS`]. A scheduling pause with no additional queued media retains
/// every frame; it is not evidence that this destination cannot keep up.
///
/// Kept as a pure value type with no I/O so the timeline rules can be unit-tested.
#[derive(Debug)]
struct WireTimeline {
    clock: tokio::time::Instant,
    catch_up: CatchUp,
    /// False until the first keyframe of the current publish is seen; while false nothing
    /// is emitted, because a decoder cannot start mid-GOP.
    armed: bool,
    /// True once `base` has been anchored for the current publish.
    based: bool,
    /// Source DTS that maps to wire-time 0. Set once, on the first keyframe of the publish.
    base: i64,
    /// Last wire DTS emitted per track ([`Track::index`]); `-1` before the first frame.
    last_out: [i64; Track::COUNT],
    /// While re-priming after a pump drop, the source DTS of the last dropped packet: the
    /// timeline stays un-armed and skips every unit whose DTS is below this, so it re-arms
    /// only on a keyframe at/after the hole rather than on a stale backlog keyframe whose
    /// GOP leads into the hole. [`NO_GAP`] when there is no pending re-prime.
    resume_after: i64,
}

impl WireTimeline {
    fn new() -> Self {
        Self {
            clock: tokio::time::Instant::now(),
            catch_up: CatchUp::default(),
            armed: false,
            based: false,
            base: 0,
            last_out: [-1; Track::COUNT],
            resume_after: NO_GAP,
        }
    }

    /// A fresh publish was accepted: forget the previous connection's timeline entirely.
    fn reset(&mut self) {
        *self = Self::new();
    }

    /// The pump dropped a packet at `hole_dts` for this destination, so the current GOP has
    /// a hole: re-prime from the first keyframe at/after `hole_dts`. Deliberately leaves
    /// `base`/`last_out` untouched so the wire timeline continues forward rather than
    /// rewinding. Records the *furthest* hole seen while un-armed so a second drop
    /// during the same re-prime pushes the resume point forward, never back.
    fn on_gap(&mut self, hole_dts: i64) {
        self.armed = false;
        self.catch_up.clear();
        self.resume_after = self.resume_after.max(hole_dts);
    }

    /// Whether the next unit still has to (re-)arm the timeline on a keyframe - i.e. the
    /// caller should re-send the sequence headers when it next emits.
    fn needs_keyframe(&self) -> bool {
        !self.armed
    }

    /// Whether the timeline has started this publish, so a unit it now skips is content
    /// viewers lose rather than the normal wait for the first keyframe.
    fn started(&self) -> bool {
        self.based
    }

    /// Recovery requires an old queue entry and more than the ceiling of media behind it.
    /// Returns `true` once when the destination starts skipping the stale GOP.
    fn check_backlog(
        &mut self,
        source_dts: i64,
        queued_at: tokio::time::Instant,
        newest_dts: i64,
    ) -> bool {
        let waited = tokio::time::Instant::now().saturating_duration_since(queued_at);
        if waited.as_millis() as i64 <= CATCH_UP_CEILING_MS
            || newest_dts.saturating_sub(source_dts) <= CATCH_UP_CEILING_MS
        {
            return false;
        }
        let was_sending = self.armed;
        self.on_gap(source_dts + 1);
        was_sending
    }

    /// Wait until `out_dts` may leave under the catch-up rate bound, then record its release.
    async fn pace(&mut self, out_dts: i64) {
        if let Some(due) = self.catch_up.earliest(out_dts) {
            tokio::time::sleep_until(self.clock + Duration::from_millis(due.max(0) as u64)).await;
        }
        self.catch_up
            .release(self.clock.elapsed().as_millis() as i64, out_dts);
    }

    fn audio_header_sent(&mut self, track: Track, out_dts: i64) {
        let last = &mut self.last_out[track.index()];
        *last = (*last).max(out_dts);
    }

    /// Map one unit's source DTS to its wire DTS, or `None` if it must be skipped (a
    /// non-keyframe arriving while waiting to (re-)arm). Anchors `base` on the first
    /// keyframe of the publish only; on a re-prime it keeps the existing anchor so the wire
    /// DTS never decreases. The per-track guard also absorbs the A/V snap placing an audio
    /// frame just before the arming keyframe.
    fn map(&mut self, track: Track, dts: i64, is_key: bool) -> Option<i64> {
        if !self.armed {
            // After a pump drop, skip everything up to the discontinuity - including any
            // backlog keyframe *before* the hole, whose GOP runs straight into the dropped
            // packets. Only a keyframe at/after the hole starts a clean GOP.
            if dts < self.resume_after {
                return None;
            }
            if !is_key {
                return None;
            }
            if !self.based {
                self.base = dts;
                self.based = true;
            }
            self.armed = true;
            // Re-primed cleanly; the pending hole is behind us now.
            self.resume_after = NO_GAP;
        }
        let idx = track.index();
        let mut out = (dts - self.base).max(0);
        if out <= self.last_out[idx] {
            out = self.last_out[idx] + 1;
        }
        // Both audio tracks travel as one kind of RTMP message, whose timestamps are sent as
        // the step from the last one: a step back between them would read as a 49-day jump.
        let other = match track {
            Track::Video => -1,
            Track::Audio => self.last_out[Track::VodAudio.index()],
            Track::VodAudio => self.last_out[Track::Audio.index()],
        };
        out = out.max(other);
        self.last_out[idx] = out;
        Some(out)
    }
}

/// Write one unit on this destination's own timeline.
async fn write_unit(
    stream: &mut EgressStream,
    session: &mut ClientSession,
    status: &Arc<TargetStatus>,
    unit: &QueuedUnit,
    timeline: &mut WireTimeline,
) -> Result<()> {
    // A dropped packet leaves a hole no decoder can follow. Re-prime from the first
    // keyframe *at or after* the discontinuity instead of writing a broken GOP - the same
    // rule the engine follows when it splices. This does NOT rewind the wire clock.
    // Read-and-clear the drop position; a later burst re-sets it via `fetch_max`.
    let hole = status.gap.swap(NO_GAP, Ordering::Relaxed);
    if hole != NO_GAP {
        timeline.on_gap(hole);
    }
    if timeline.check_backlog(
        unit.dts,
        unit.queued_at,
        status.newest_queued_dts.load(Ordering::Relaxed),
    ) {
        status.catch_up_skips.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            ceiling_ms = CATCH_UP_CEILING_MS,
            "destination fell behind; skipping ahead to the next keyframe"
        );
    }
    let arming = timeline.needs_keyframe();
    let Some(out) = timeline.map(unit.track, unit.dts, unit.is_key) else {
        // Waiting for the next keyframe to (re-)arm; nothing to send yet. Before the first
        // keyframe of the publish that is the normal start, not lost content.
        if timeline.started() {
            status.skipped.fetch_add(1, Ordering::Relaxed);
        }
        return Ok(());
    };
    // RTMP timestamps are 32-bit and wrap at 2^32 (~49.7 days of wire time); `RtmpTimestamp`
    // and the peer both handle the rollover. `out` is always >= 0 here, so `as u32` truncates
    // to the low 32 bits == `out mod 2^32` - the spec-correct wrap. Clamping at u32::MAX would
    // instead freeze the wire clock, stalling pacing on the (astronomically rare) very long run.
    let at = RtmpTimestamp::new(out as u32);

    timeline.pace(out).await;
    let _writing = status.begin_write();

    // The keyframe's immutable header snapshot belongs to its buffered input epoch.
    // Re-send metadata at GOP boundaries too, including when it arrived after publish.
    if unit.is_key {
        if let Some(metadata) = unit.headers.as_ref().and_then(|h| h.metadata.as_ref()) {
            let result = session.publish_metadata(metadata)?;
            write_client_results(stream, vec![result]).await?;
        }
    }

    if arming {
        // We just (re-)armed on a keyframe: re-send the sequence headers ahead of it so a
        // decoder that joined or re-primed mid-stream can decode it. Send them at
        // the keyframe's own wire time - never a fixed 0 - so the video track does not step
        // backwards on a mid-stream re-prime.
        let headers = unit.headers.as_ref();
        if let Some(v) = headers.and_then(|h| h.video.clone()) {
            let r = session.publish_video_data(v, at, false)?;
            write_client_results(stream, vec![r]).await?;
        }
        let vod_audio = headers
            .filter(|_| status.vod_track)
            .and_then(|h| h.vod_audio.clone());
        for (track, header) in [
            (Track::Audio, headers.and_then(|h| h.audio.clone())),
            (Track::VodAudio, vod_audio),
        ] {
            if let Some(a) = header {
                let r = session.publish_audio_data(a, at, false)?;
                write_client_results(stream, vec![r]).await?;
                timeline.audio_header_sent(track, out);
            }
        }
    }

    let r = match unit.track {
        Track::Video => session.publish_video_data(unit.payload.clone(), at, false)?,
        Track::Audio | Track::VodAudio => {
            session.publish_audio_data(unit.payload.clone(), at, false)?
        }
    };
    write_client_results(stream, vec![r]).await?;
    Ok(())
}

/// End a publish the way a broadcaster expects: `deleteStream`, flush, then FIN.
async fn end_publish(stream: &mut EgressStream, session: &mut ClientSession, publishing: bool) {
    if publishing {
        if let Ok(results) = session.stop_publishing() {
            let _ = write_client_results(stream, results).await;
        }
    }
    let _ = stream.flush().await;
    // Give the service a moment to process the deleteStream before the FIN.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let _ = stream.shutdown().await;
}

// unit: socket, publish and writer faults injected at the relay seams, which cannot be triggered on demand.
#[cfg(test)]
mod service_tests {
    use super::{service_for_host, suggest_name};

    #[tokio::test]
    async fn a_clean_stream_end_returns_the_writer_to_waiting_without_retry_backoff() {
        use super::*;
        use tokio::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = crate::rtmp::server_handshake(&mut socket).await.unwrap();
            let mut bytes = [0; 4096];
            if received.is_empty() {
                let n = socket.read(&mut bytes).await.unwrap();
                received.extend_from_slice(&bytes[..n]);
            }
            assert!(
                !received.is_empty(),
                "The writer must send its RTMP connect request"
            );
            ready_tx.send(()).unwrap();
            while socket.read(&mut bytes).await.unwrap() != 0 {}
        });
        let shared = Arc::new(Shared::new(streamshift_core::engine::RelayEngine::new(
            &streamshift_core::config::Config {
                default_delay_secs: 0,
                ..Default::default()
            },
        )));
        shared.set_obs(true).await;
        let status = Arc::new(TargetStatus::default());
        let (_tx, rx) = mpsc::channel(1);
        let target = parse_rtmp_url(&format!("rtmp://127.0.0.1:{port}/app/fixture")).unwrap();
        let writer = AbortOnDrop(tokio::spawn(run_target_loop(
            shared.clone(),
            target,
            "fixture".into(),
            status.clone(),
            rx,
        )));
        tokio::time::timeout(Duration::from_secs(2), ready_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.state(), ST_CONNECTING);
        shared.set_obs(false).await;
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_millis(250), async {
            while status.state() != ST_IDLE {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("A normal stream end must wait for OBS, without entering retry backoff");
        assert!(status.error.lock().unwrap().is_none());
        assert!(
            !writer.0.is_finished(),
            "The same writer must remain available for the next stream"
        );
    }

    #[test]
    fn publish_rejections_lead_tiktok_to_its_key_without_echoing_server_text() {
        for code in [
            "NetStream.Publish.BadName",
            "NetStream.Publish.Denied",
            "NetStream.Publish.Rejected",
        ] {
            assert_eq!(
                super::publish_rejection("push-rtmp-l11-sg01.tiktokcdn.com", code),
                Some(super::TIKTOK_KEY_REJECTED)
            );
            assert_eq!(
                super::publish_rejection("example.invalid", code),
                Some("destination rejected the publish request")
            );
        }
        assert_eq!(
            super::publish_rejection("push.tiktok.com", "NetStream.Publish.Failed"),
            Some("destination could not start publishing")
        );
        assert_eq!(
            super::publish_rejection("push.tiktok.com", "untrusted-key-echo"),
            None
        );
    }

    /// Decode the bytes Mora writes after the handshake and return the `connect` command
    /// object, applying the client's SetChunkSize as a server would.
    fn connect_properties(
        target: &crate::rtmp::EgressTarget,
    ) -> std::collections::HashMap<String, rml_rtmp::rml_amf0::Amf0Value> {
        use rml_rtmp::chunk_io::ChunkDeserializer;
        use rml_rtmp::messages::RtmpMessage;
        use rml_rtmp::rml_amf0::Amf0Value;
        use rml_rtmp::sessions::ClientSessionResult;

        let (_session, opening) = super::open_client_session(target).unwrap();
        let mut deserializer = ChunkDeserializer::new();
        for result in opening {
            let ClientSessionResult::OutboundResponse(packet) = result else {
                continue;
            };
            let mut input: &[u8] = &packet.bytes;
            while let Some(payload) = deserializer.get_next_message(input).unwrap() {
                input = &[];
                match payload.to_rtmp_message().unwrap() {
                    RtmpMessage::SetChunkSize { size } => {
                        deserializer.set_max_chunk_size(size as usize).unwrap();
                    }
                    RtmpMessage::Amf0Command {
                        command_name,
                        command_object: Amf0Value::Object(properties),
                        ..
                    } if command_name == "connect" => return properties,
                    _ => {}
                }
            }
        }
        panic!("Mora sent no connect command");
    }

    // TikTok's ingest closed every connection straight after a connect without tcUrl
    // (28 Nov 2026); OBS always sends it.
    #[test]
    fn connect_carries_tc_url_without_the_stream_key() {
        use rml_rtmp::rml_amf0::Amf0Value;
        for (url, tc_url) in [
            (
                "rtmps://push-rtmp-l77-tt04.tiktokcdn-eu.com/game/stream-1?expire=1&sign=SECRET",
                "rtmps://push-rtmp-l77-tt04.tiktokcdn-eu.com:443/game",
            ),
            (
                "rtmp://ingest.example.invalid/app/live_SECRET",
                "rtmp://ingest.example.invalid:1935/app",
            ),
        ] {
            let target = crate::rtmp::parse_rtmp_url(url).unwrap();
            let properties = connect_properties(&target);
            assert_eq!(
                properties.get("tcUrl"),
                Some(&Amf0Value::Utf8String(tc_url.into())),
                "{tc_url}"
            );
            assert_eq!(
                properties.get("app"),
                Some(&Amf0Value::Utf8String(target.app.clone()))
            );
            assert!(
                !format!("{properties:?}").contains("SECRET"),
                "connect must not carry the stream key"
            );
        }
    }

    #[test]
    fn ingest_hosts_map_to_their_service() {
        for (host, service) in [
            ("ingest.global-contribute.live-video.net", "twitch"),
            ("usw20.contribute.live-video.net", "twitch"),
            ("live.twitch.tv", "twitch"),
            ("fa723fc1b171.global-contribute.live-video.net", "kick"),
            ("a.rtmps.youtube.com", "youtube"),
            ("push-rtmp-l11-sg01.tiktokcdn.com", "tiktok"),
            ("my-server.example", "custom"),
            ("kick.com.evil.example", "custom"),
        ] {
            assert_eq!(service_for_host(host), service, "{host}");
        }
        assert_eq!(
            suggest_name("fa723fc1b171.global-contribute.live-video.net"),
            "Kick"
        );
        assert_eq!(
            suggest_name("ingest.global-contribute.live-video.net"),
            "Twitch"
        );
    }
}

// unit: socket, publish and writer faults injected at the relay seams, which cannot be triggered on demand.
#[cfg(test)]
mod tests {
    // unit: a queue only fills behind a receiver stalled for seconds; the socket tests cover that.
    #[tokio::test]
    async fn room_for_the_vod_track_never_lengthens_the_streams_own_queue() {
        use super::*;
        use streamshift_core::{config::Config, engine::RelayEngine};
        let pool = EgressPool::new(Arc::new(Shared::new(RelayEngine::new(&Config::default()))));
        pool.set_targets(vec![TargetSpec {
            orientation: Orientation::Landscape,
            id: "twitch".into(),
            name: "Twitch".into(),
            url: "rtmp://127.0.0.1:9/app/fixture".into(),
            enabled: false,
            vod_track: true,
        }])
        .await
        .unwrap();
        for with_vod in [false, true] {
            let (tx, mut rx) = mpsc::channel(QUEUE_CAP_WITH_VOD_TRACK);
            let status = {
                let mut targets = pool.targets.lock().await;
                targets[0].tx = Some(tx);
                targets[0].status.set_state(ST_LIVE);
                targets[0].status.clone()
            };
            let before = status.dropped.load(Ordering::Relaxed);
            let send = |track, dts| WireUnit {
                track,
                dts,
                payload: Bytes::from_static(&[0; 8]),
                is_key: false,
                headers: None,
            };
            for dts in 0..QUEUE_CAP as i64 + 1 {
                if with_vod && dts % 3 == 0 {
                    pool.fan_out(&send(Track::VodAudio, dts)).await;
                }
                pool.fan_out(&send(Track::Video, dts)).await;
            }
            let mut stream = 0;
            while let Ok(unit) = rx.try_recv() {
                stream += usize::from(unit.track == Track::Video);
            }
            assert_eq!(stream, QUEUE_CAP, "with the VOD track: {with_vod}");
            assert_eq!(status.dropped.load(Ordering::Relaxed) - before, 1);
            assert_eq!(status.pending_vod.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn queued_keyframes_charge_their_retained_headers() {
        use super::*;
        let status = Arc::new(TargetStatus::default());
        let bytes = Bytes::from(vec![0; 2 * 1024 * 1024]);
        let unit = WireUnit {
            track: Track::Video,
            dts: 0,
            payload: bytes.clone(),
            is_key: true,
            headers: Some(Arc::new(HeaderPair {
                video: Some(bytes.clone()),
                audio: Some(bytes),
                vod_audio: None,
                metadata: None,
            })),
        };
        let first = QueuedUnit::new(unit.clone(), &status).unwrap();
        let second = QueuedUnit::new(unit.clone(), &status).unwrap();
        assert!(
            QueuedUnit::new(unit, &status).is_none(),
            "keyframe headers cannot bypass the byte budget"
        );
        assert_eq!(
            status.pending_bytes.load(Ordering::Relaxed),
            12 * 1024 * 1024
        );
        drop((first, second));
        assert_eq!(status.pending_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn large_frames_are_bounded_per_output_without_blocking_a_healthy_one() {
        use super::*;
        let shared = Arc::new(Shared::new(streamshift_core::engine::RelayEngine::new(
            &streamshift_core::config::Config::default(),
        )));
        let pool = EgressPool::new(shared);
        let specs = ["stalled", "healthy"].map(|name| TargetSpec {
            orientation: Orientation::Landscape,
            id: name.into(),
            name: name.into(),
            url: "rtmp://127.0.0.1:9/app/fixture".into(),
            enabled: false,
            vod_track: false,
        });
        pool.set_targets(specs.to_vec()).await.unwrap();
        let (slow_tx, mut slow_rx) = mpsc::channel(QUEUE_CAP);
        let (fast_tx, mut fast_rx) = mpsc::channel(QUEUE_CAP);
        let statuses = {
            let mut targets = pool.targets.lock().await;
            targets[0].tx = Some(slow_tx);
            targets[1].tx = Some(fast_tx);
            for target in targets.iter() {
                target.status.set_state(ST_LIVE);
            }
            [targets[0].status.clone(), targets[1].status.clone()]
        };
        let payload = Bytes::from(vec![0; 2 * 1024 * 1024]);
        for dts in 0..10 {
            pool.fan_out(&WireUnit {
                track: Track::Video,
                dts,
                payload: payload.clone(),
                is_key: true,
                headers: None,
            })
            .await;
            drop(
                fast_rx
                    .try_recv()
                    .expect("healthy output keeps every frame"),
            );
        }
        let mut pending = Vec::new();
        while let Ok(unit) = slow_rx.try_recv() {
            pending.push(unit);
        }
        assert_eq!(
            pending.len(),
            8,
            "stalled output must retain at most 16 MiB, even below the packet-count cap"
        );
        assert_eq!(statuses[0].dropped.load(Ordering::Relaxed), 2);
        assert_eq!(
            statuses[0].gap.load(Ordering::Relaxed),
            9,
            "recovery must re-prime past the last dropped packet"
        );
        assert_eq!(statuses[1].dropped.load(Ordering::Relaxed), 0);
        drop(pending);
        pool.fan_out(&WireUnit {
            track: Track::Video,
            dts: 10,
            payload,
            is_key: true,
            headers: None,
        })
        .await;
        assert!(
            slow_rx.try_recv().is_ok(),
            "finished or cancelled sends return their byte budget"
        );
        pool.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn statistics_tick_keeps_the_input_gate_and_pump_responsive() {
        use super::*;
        use streamshift_core::{config::Config, engine::RelayEngine};
        for orientation in [Orientation::Landscape, Orientation::Vertical] {
            let mut shared = Shared::new(RelayEngine::new(&Config {
                default_delay_secs: 0,
                ..Config::default()
            }));
            shared.orientation = orientation;
            let shared = Arc::new(shared);
            shared.set_obs(true).await;
            let pool = EgressPool::new(shared.clone());
            let spec = TargetSpec {
                orientation,
                id: "telemetry-fixture".into(),
                name: "Synthetic sink".into(),
                url: "rtmp://127.0.0.1:1/live/synthetic".into(),
                enabled: false,
                vod_track: false,
            };
            // A controlled writer boundary keeps the actual pump live without a network.
            let mut target = pool.spawn_target(spec.clone(), parse_rtmp_url(&spec.url).unwrap());
            let (tx, mut rx) = mpsc::channel(QUEUE_CAP);
            target.spec.enabled = true;
            target.status.set_state(ST_LIVE);
            target.tx = Some(tx);
            target.task = Some(tokio::spawn(
                async move { while rx.recv().await.is_some() {} },
            ));
            pool.targets.lock().await.push(target);
            let pump = tokio::spawn(pump_loop(shared.clone(), pool.clone()));
            for _ in 0..STATS_EVERY + 20 {
                tokio::time::advance(PUMP_TICK).await;
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
            }
            let ticks = shared.pump_wakeups();
            let snapshot = tokio::time::timeout(Duration::from_millis(50), shared.snapshot()).await;
            pump.abort();
            let _ = pump.await;
            pool.shutdown().await;
            assert!(
                snapshot.is_ok(),
                "{orientation:?}: telemetry must not retain the input gate"
            );
            assert!(
                ticks > u64::from(STATS_EVERY),
                "{orientation:?}: must cross the actual statistics branch, got {ticks}"
            );
        }
    }

    #[test]
    fn pump_cadence_reports_percentiles_the_longest_interval_and_late_ticks() {
        use super::{CadenceSummary, PumpCadence};
        use std::time::Duration;
        let c = PumpCadence::default();
        assert_eq!(c.summary(), CadenceSummary::default());
        for _ in 0..97 {
            c.record(Duration::from_micros(5_200));
        }
        c.record(Duration::from_millis(16));
        c.record(Duration::from_millis(70));
        c.record(Duration::from_millis(1_700));
        assert_eq!(
            c.summary(),
            CadenceSummary {
                ticks: 100,
                p50_ms: 6,
                p99_ms: 100,
                max_ms: 1_700,
                late: 2,
            }
        );
        // A new broadcast starts clean, and a percentile never exceeds what was measured.
        c.reset();
        c.record(Duration::from_millis(3));
        let s = c.summary();
        assert_eq!(
            (s.ticks, s.p50_ms, s.p99_ms, s.max_ms, s.late),
            (1, 3, 3, 3, 0)
        );
    }

    // ── Session drop evidence must outlive the writers that recorded it ────────────────
    //
    // A `TargetStatus` belongs to ONE writer, and reconciliation throws the writer away when
    // the endpoint is edited, the destination is switched off or on, or `supervise` restarts a
    // task that died. Every one of those is an ordinary event; none of them means the
    // broadcast did not drop anything. Before the session ledger, each of them silently reset
    // the count and handed the operator back an all-clear.
    //
    // These drive the pool directly and inject drops the way the pump's `try_send` failure
    // path does. Destinations point at 127.0.0.1:1 - nothing listens there, so a writer fails
    // locally and instantly rather than reaching for a real service.
    mod session_drop_ledger {
        use super::super::{EgressPool, TargetSpec};
        use std::sync::atomic::Ordering;
        use std::sync::Arc;
        use std::time::Duration;
        use streamshift_core::config::Config;
        use streamshift_core::engine::RelayEngine;

        fn pool() -> Arc<EgressPool> {
            let core = Config {
                default_delay_secs: 0,
                max_delay_secs: 60,
                ..Config::default()
            };
            EgressPool::new(Arc::new(crate::rtmp::Shared::new(RelayEngine::new(&core))))
        }

        fn spec(name: &str, url: &str, enabled: bool) -> TargetSpec {
            TargetSpec {
                orientation: crate::egress::Orientation::Landscape,
                id: name.into(),
                name: name.into(),
                url: url.into(),
                enabled,
                vod_track: false,
            }
        }

        /// Pretend a writer lost `n` packets, exactly as `fan_out` does when `try_send` fails.
        async fn inject(pool: &EgressPool, name: &str, n: u64) {
            let targets = pool.targets.lock().await;
            targets
                .iter()
                .find(|t| t.spec.name == name)
                .unwrap_or_else(|| panic!("destination {name} exists"))
                .status
                .dropped
                .fetch_add(n, Ordering::Relaxed);
        }

        async fn row_drops(pool: &EgressPool, name: &str) -> u64 {
            pool.snapshots()
                .await
                .into_iter()
                .find(|s| s.name == name)
                .map(|s| s.dropped)
                .unwrap_or(0)
        }

        #[tokio::test]
        async fn identity_survives_rename_and_endpoint_edit_but_not_remove_and_readd() {
            let p = pool();
            let mut destination = spec("Old", "rtmp://example.invalid/app/key", false);
            p.set_targets(vec![destination.clone()]).await.unwrap();
            inject(&p, "Old", 7).await;
            destination.name = "Renamed".into();
            p.set_targets(vec![destination.clone()]).await.unwrap();
            assert_eq!(row_drops(&p, "Renamed").await, 7);
            destination.url = "rtmp://example.invalid/app/new-key".into();
            p.set_targets(vec![destination.clone()]).await.unwrap();
            inject(&p, "Renamed", 3).await;
            destination.name = "Again".into();
            p.set_targets(vec![destination.clone()]).await.unwrap();
            assert_eq!(row_drops(&p, "Again").await, 10);
            p.set_targets(vec![]).await.unwrap();
            destination.id = "new-destination".into();
            p.set_targets(vec![destination]).await.unwrap();
            assert_eq!(row_drops(&p, "Again").await, 0);
            assert_eq!(p.session_losses().await.dropped, 10);
            p.reset_broadcast().await;
            assert_eq!(p.session_losses().await.dropped, 0);
        }

        /// **The headline case.** One destination drops, is switched off and back on while
        /// another stays in the list, and the broadcast must still know packets were lost.
        #[tokio::test]
        async fn disabling_and_re_enabling_a_destination_keeps_its_drops() {
            let p = pool();
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", false),
            ])
            .await
            .expect("targets accepted");
            inject(&p, "YouTube", 4).await;
            assert_eq!(p.session_losses().await.dropped, 4);

            // Switch YouTube on: the enabled flag is part of the connection identity, so this
            // replaces its writer and its status.
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", true),
            ])
            .await
            .expect("enable accepted");
            assert_eq!(
                p.session_losses().await.dropped,
                4,
                "switching a destination on must not erase what it lost"
            );

            // ...and off again, replacing it once more.
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", false),
            ])
            .await
            .expect("disable accepted");
            assert_eq!(
                p.session_losses().await.dropped,
                4,
                "switching it back off must not erase it either"
            );
            assert_eq!(
                row_drops(&p, "YouTube").await,
                4,
                "and the destination's own row still carries the count"
            );
            p.shutdown().await;
        }

        /// Re-pointing a destination at a different endpoint replaces the writer. The id is
        /// the stable identity, so the count follows it.
        #[tokio::test]
        async fn replacing_a_destination_endpoint_keeps_its_drops() {
            let p = pool();
            p.set_targets(vec![spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false)])
                .await
                .expect("targets accepted");
            inject(&p, "Twitch", 7).await;

            p.set_targets(vec![spec(
                "Twitch",
                "rtmp://127.0.0.1:1/app/DIFFERENT",
                false,
            )])
            .await
            .expect("endpoint change accepted");

            assert_eq!(
                p.session_losses().await.dropped,
                7,
                "correcting a mistyped stream key must not read as a clean broadcast"
            );
            assert_eq!(row_drops(&p, "Twitch").await, 7);
            p.shutdown().await;
        }

        /// Drops accumulate across a replacement rather than restarting from the new writer.
        #[tokio::test]
        async fn drops_accumulate_across_a_replacement() {
            let p = pool();
            p.set_targets(vec![spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false)])
                .await
                .expect("targets accepted");
            inject(&p, "Twitch", 3).await;
            p.set_targets(vec![spec("Twitch", "rtmp://127.0.0.1:1/app/k2", false)])
                .await
                .expect("replacement accepted");
            inject(&p, "Twitch", 5).await;

            assert_eq!(
                p.session_losses().await.dropped,
                8,
                "the retired writer's 3 and the current writer's 5 both belong to this broadcast"
            );
            assert_eq!(row_drops(&p, "Twitch").await, 8);
            p.shutdown().await;
        }

        /// `supervise` restarting a writer that died is exactly when packets go missing, so it
        /// is the worst possible place to destroy the evidence.
        #[tokio::test]
        async fn supervise_restarting_a_dead_writer_keeps_its_drops() {
            let p = pool();
            p.set_targets(vec![spec("Twitch", "rtmp://127.0.0.1:1/app/k1", true)])
                .await
                .expect("targets accepted");
            inject(&p, "Twitch", 11).await;

            // Make the writer look like it ended on its own, which is what supervise reacts to.
            {
                let mut targets = p.targets.lock().await;
                if let Some(task) = targets[0].task.take() {
                    task.abort();
                    let _ = task.await;
                }
                targets[0].task = Some(tokio::spawn(async {}));
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            p.supervise().await;

            assert_eq!(
                p.session_losses().await.dropped,
                11,
                "a writer fault must not wipe the drops that fault caused"
            );
            p.shutdown().await;
        }

        /// Removing a destination takes its row away, but the packets it lost remain something
        /// this broadcast did.
        #[tokio::test]
        async fn removing_a_destination_keeps_its_drops_in_the_session_total() {
            let p = pool();
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", false),
            ])
            .await
            .expect("targets accepted");
            inject(&p, "YouTube", 6).await;

            p.set_targets(vec![spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false)])
                .await
                .expect("removal accepted");

            assert_eq!(p.snapshots().await.len(), 1, "the row is gone");
            assert_eq!(
                p.session_losses().await.dropped,
                6,
                "...but the broadcast still dropped 6 packets"
            );
            p.shutdown().await;
        }

        /// The clean baseline. An ordinary session that never drops anything reports zero
        /// through every edit, so the good verdict stays reachable and this cannot cry wolf.
        #[tokio::test]
        async fn a_session_that_drops_nothing_reports_zero() {
            let p = pool();
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/k1", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", false),
            ])
            .await
            .expect("targets accepted");
            p.set_targets(vec![
                spec("Twitch", "rtmp://127.0.0.1:1/app/CHANGED", false),
                spec("YouTube", "rtmp://127.0.0.1:1/app/k2", true),
            ])
            .await
            .expect("edits accepted");
            assert_eq!(
                p.session_losses().await.dropped,
                0,
                "edits alone must never invent a drop"
            );
            p.shutdown().await;
        }
    }

    use super::{Duration, Track, WireTimeline, QUEUE_CAP};
    use streamshift_core::delay::{CATCH_UP_BURST_MS, CATCH_UP_RATE_PPM};

    #[tokio::test]
    async fn drain_waits_for_a_dequeued_packet_until_its_send_finishes() {
        use super::*;
        let shared = Arc::new(Shared::new(streamshift_core::engine::RelayEngine::new(
            &streamshift_core::config::Config::default(),
        )));
        let pool = EgressPool::new(shared);
        pool.set_targets(vec![TargetSpec {
            orientation: crate::egress::Orientation::Landscape,
            id: "fixture".into(),
            name: "fixture".into(),
            url: "rtmp://127.0.0.1:9/app/fixture".into(),
            enabled: true,
            vod_track: false,
        }])
        .await
        .unwrap();
        let status = pool.targets.lock().await[0].status.clone();
        status.set_state(ST_LIVE);
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(
            QueuedUnit::new(
                WireUnit {
                    track: Track::Video,
                    dts: 0,
                    payload: Bytes::from_static(b"fixture"),
                    is_key: true,
                    headers: None,
                },
                &status,
            )
            .expect("small fixture fits byte budget"),
        )
        .unwrap_or_else(|_| panic!("fixture queue"));
        assert!(!pool.queues_drained().await);
        let sending = rx.recv().await.unwrap();
        assert_eq!(status.pending_bytes.load(Ordering::Relaxed), 7);
        assert_eq!(tx.capacity(), 1, "the queue itself is now empty");
        assert!(
            !pool.queues_drained().await,
            "an in-flight send is still part of the tail"
        );
        drop(sending);
        assert_eq!(status.pending_bytes.load(Ordering::Relaxed), 0);
        assert!(pool.queues_drained().await);
        pool.shutdown().await;
    }

    /// A destination writer driven tick by tick under paused time, following the same steps as
    /// `write_unit`: backlog check, keyframe mapping, catch-up wait, send. A send can be made
    /// slow to model a destination whose socket stalls.
    struct SimWriter {
        timeline: WireTimeline,
        queue: std::collections::VecDeque<super::QueuedUnit>,
        status: std::sync::Arc<super::TargetStatus>,
        /// The unit being paced: mapped, waiting for its catch-up slot.
        head: Option<(Track, i64)>,
        busy_until: i64,
        /// `(send ms, track, wire dts)`.
        sent: Vec<(i64, Track, i64)>,
        skipped: u64,
        catch_up_skips: u64,
    }

    impl SimWriter {
        fn new() -> Self {
            SimWriter {
                timeline: WireTimeline::new(),
                queue: Default::default(),
                status: std::sync::Arc::new(super::TargetStatus::default()),
                head: None,
                busy_until: 0,
                sent: Vec::new(),
                skipped: 0,
                catch_up_skips: 0,
            }
        }

        fn enqueue(&mut self, unit: super::WireUnit) {
            assert!(
                self.queue.len() < QUEUE_CAP,
                "the destination queue overflowed"
            );
            self.queue.push_back(
                super::QueuedUnit::new(unit, &self.status).expect("fixture fits byte budget"),
            );
        }

        /// Send everything due at `now`. `send_ms` gives how long a send blocks.
        fn step(&mut self, now: i64, send_ms: impl Fn(Track, i64) -> i64) {
            while now >= self.busy_until {
                if self.head.is_none() {
                    let Some(unit) = self.queue.pop_front() else {
                        return;
                    };
                    if self.timeline.check_backlog(
                        unit.dts,
                        unit.queued_at,
                        self.status
                            .newest_queued_dts
                            .load(std::sync::atomic::Ordering::Relaxed),
                    ) {
                        self.catch_up_skips += 1;
                    }
                    match self.timeline.map(unit.track, unit.dts, unit.is_key) {
                        Some(out) => self.head = Some((unit.track, out)),
                        None => {
                            if self.timeline.started() {
                                self.skipped += 1;
                            }
                            continue;
                        }
                    }
                }
                let (track, out) = self.head.expect("head set");
                if self
                    .timeline
                    .catch_up
                    .earliest(out)
                    .is_some_and(|due| due > now)
                {
                    return;
                }
                self.timeline.catch_up.release(now, out);
                self.head = None;
                self.sent.push((now, track, out));
                self.busy_until = now + send_ms(track, out);
            }
        }

        fn video_sent_between(&self, from: i64, to: i64) -> usize {
            self.sent
                .iter()
                .filter(|&&(at, track, _)| track == Track::Video && (from..to).contains(&at))
                .count()
        }
    }

    /// Real engine plus one simulated destination, 1 ms per tick. OBS sends 25 fps video
    /// with a 2 s GOP and 50 audio frames/s; the pump polls every 5 ms except during
    /// `pump_stalls`. Returns the writer, the engine stats and the largest gap between
    /// capture and send seen in the final 10 s.
    async fn run_engine_and_writer(
        delay_ms: i64,
        until: i64,
        pump_stalls: &[(i64, i64)],
        send_ms: impl Fn(Track, i64) -> i64,
    ) -> (SimWriter, streamshift_core::engine::Stats, i64) {
        use streamshift_core::config::Config;
        use streamshift_core::engine::{Ingest, PacketKind, RelayEngine};
        let mut engine = RelayEngine::new(&Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        });
        engine.set_delay_ms(delay_ms);
        for (track, kind, payload) in [
            (Track::Video, PacketKind::VideoSeqHeader, vec![0x17, 0]),
            (Track::Audio, PacketKind::AudioSeqHeader, vec![0xAF, 0]),
        ] {
            engine.ingest(Ingest {
                track,
                kind,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload,
            });
        }
        let headers = super::HeaderCache::default();
        let mut writer = SimWriter::new();
        let mut worst = 0;
        for now in 0..=until {
            if now % 40 == 0 {
                let key = now % 2000 == 0;
                let mut payload = vec![if key { 0x17 } else { 0x27 }, 1];
                payload.extend_from_slice(&now.to_le_bytes());
                engine.ingest(Ingest {
                    track: Track::Video,
                    kind: PacketKind::Media,
                    dts: now,
                    cts: 0,
                    is_idr: key,
                    payload,
                });
            }
            if now % 20 == 0 {
                let mut payload = vec![0xAF, 1];
                payload.extend_from_slice(&now.to_le_bytes());
                engine.ingest(Ingest {
                    track: Track::Audio,
                    kind: PacketKind::Media,
                    dts: now,
                    cts: 0,
                    is_idr: false,
                    payload,
                });
            }
            let stalled = pump_stalls
                .iter()
                .any(|&(at, len)| (at..at + len).contains(&now));
            if now % 5 == 0 && !stalled {
                for p in engine.poll(now) {
                    if p.kind == PacketKind::Metadata {
                        continue;
                    }
                    if p.kind == PacketKind::Media && now >= until - 10_000 {
                        let mut captured = [0u8; 8];
                        captured.copy_from_slice(&p.payload[2..10]);
                        worst = worst.max(now - i64::from_le_bytes(captured));
                    }
                    writer.enqueue(super::WireUnit::from_packet(p, &headers));
                }
            }
            writer.step(now, &send_ms);
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        (writer, engine.stats(), worst)
    }

    #[tokio::test(start_paused = true)]
    async fn a_process_pause_does_not_turn_an_empty_destination_into_a_slow_one() {
        let mut writer = SimWriter::new();
        let frame = |dts, is_key| super::WireUnit {
            track: Track::Video,
            dts,
            is_key,
            payload: bytes::Bytes::from_static(&[0x27, 1, 0, 0, 0]),
            headers: None,
        };
        writer.enqueue(frame(0, true));
        writer.step(0, |_, _| 0);
        writer.enqueue(frame(40, false));
        // Neither the pump nor the writer runs during a process scheduling pause.
        tokio::time::advance(Duration::from_millis(3_500)).await;
        writer.step(3_500, |_, _| 0);
        assert_eq!(
            writer
                .sent
                .iter()
                .map(|&(_, _, dts)| dts)
                .collect::<Vec<_>>(),
            [0, 40],
            "A clock jump with no accumulated media backlog must retain the next frame"
        );
        assert_eq!(writer.catch_up_skips, 0);
        assert_eq!(writer.skipped, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn queue_admission_distinguishes_a_clock_pause_from_accumulated_media() {
        use super::*;
        let status = Arc::new(TargetStatus::default());
        let make = |dts| {
            QueuedUnit::new(
                WireUnit {
                    track: Track::Video,
                    dts,
                    is_key: false,
                    payload: Bytes::from_static(&[0x27, 1, 0, 0, 0]),
                    headers: None,
                },
                &status,
            )
            .unwrap()
        };
        let mut timeline = WireTimeline::new();
        assert_eq!(timeline.map(Track::Video, 0, true), Some(0));
        let waiting = make(40);
        tokio::time::advance(Duration::from_millis(3_500)).await;
        assert!(!timeline.check_backlog(
            waiting.dts,
            waiting.queued_at,
            status.newest_queued_dts.load(Ordering::Relaxed)
        ));
        let queued_boundary = make(3_040);
        assert!(!timeline.check_backlog(
            waiting.dts,
            waiting.queued_at,
            status.newest_queued_dts.load(Ordering::Relaxed)
        ));
        let queued_over_boundary = make(3_041);
        assert!(timeline.check_backlog(
            waiting.dts,
            waiting.queued_at,
            status.newest_queued_dts.load(Ordering::Relaxed)
        ));
        assert_eq!(timeline.map(Track::Video, 40, false), None);
        assert!(timeline.needs_keyframe());
        drop((waiting, queued_boundary, queued_over_boundary));
        assert_eq!(status.pending.load(Ordering::Relaxed), 0);
        assert_eq!(status.pending_bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fresh_timestamp_gap_does_not_drop_the_preceding_frame() {
        let mut writer = SimWriter::new();
        let frame = |dts, is_key| super::WireUnit {
            track: Track::Video,
            dts,
            is_key,
            payload: bytes::Bytes::from_static(&[0x27, 1, 0, 0, 0]),
            headers: None,
        };
        writer.enqueue(frame(0, true));
        writer.step(0, |_, _| 0);
        tokio::time::advance(Duration::from_millis(3_500)).await;
        writer.enqueue(frame(40, false));
        writer.enqueue(frame(4_000, true));
        writer.step(3_500, |_, _| 0);
        assert_eq!(
            writer
                .sent
                .iter()
                .map(|&(_, _, dts)| dts)
                .collect::<Vec<_>>(),
            [0, 40]
        );
        assert_eq!(writer.catch_up_skips, 0);
    }

    /// The field report: about one 150 ms scheduling hiccup every 10 s. The writer used to
    /// count each hiccup as its own backlog until it passed 3 s, then sent one frame per GOP
    /// for the rest of the broadcast.
    #[tokio::test(start_paused = true)]
    async fn upstream_hiccups_never_make_a_writer_skip() {
        let stalls: Vec<_> = (1..=38).map(|i| (i * 10_000 + 5_000, 150)).collect();
        for delay in [0, 10_000] {
            let (writer, stats, worst) =
                run_engine_and_writer(delay, 400_000, &stalls, |_, _| 0).await;
            assert_eq!(writer.catch_up_skips, 0, "delay {delay}");
            assert_eq!(writer.skipped, 0, "delay {delay}");
            assert_eq!(stats.timing_resets, 0, "delay {delay}");
            for window in (20_000..400_000).step_by(10_000) {
                let frames = writer.video_sent_between(window, window + 10_000);
                assert!(
                    (245..=255).contains(&frames),
                    "delay {delay}: {frames} frames sent in the 10 s from {window} ms"
                );
            }
            assert!(
                worst <= delay + 60,
                "delay {delay}: viewers {worst} ms behind at the end"
            );
        }
    }

    /// A pump stall beyond the catch-up ceiling is the engine's to report (one timing reset).
    /// The writer received everything late, not after waiting for its own socket, so it
    /// still sends every frame.
    #[tokio::test(start_paused = true)]
    async fn a_long_pump_stall_is_an_engine_reset_not_a_writer_skip() {
        let (writer, stats, _) =
            run_engine_and_writer(0, 60_000, &[(20_000, 3_500)], |_, _| 0).await;
        assert_eq!(stats.timing_resets, 1);
        assert_eq!(writer.catch_up_skips, 0);
        assert_eq!(writer.skipped, 0);
        for window in (30_000..60_000).step_by(10_000) {
            let frames = writer.video_sent_between(window, window + 10_000);
            assert!(
                (245..=255).contains(&frames),
                "{frames} frames from {window} ms"
            );
        }
    }

    /// A destination whose own sends stall 300 ms on every keyframe repays each backlog at no
    /// more than the catch-up rate and keeps every frame.
    #[tokio::test(start_paused = true)]
    async fn repeated_writer_stalls_recover_with_a_bounded_rate() {
        let (writer, _, worst) = run_engine_and_writer(0, 30_000, &[], |track, out| {
            if track == Track::Video && out > 0 && out % 2000 == 0 {
                300
            } else {
                0
            }
        })
        .await;
        assert_eq!(writer.catch_up_skips, 0);
        assert_eq!(writer.skipped, 0);
        let allowance = (CATCH_UP_BURST_MS + 40) * CATCH_UP_RATE_PPM / 1_000_000;
        for (i, &(t0, _, d0)) in writer.sent.iter().enumerate() {
            for &(t1, _, d1) in writer.sent[i + 1..].iter().take(200) {
                assert!(
                    (d1 - d0) * 1_000_000 <= (t1 - t0) * CATCH_UP_RATE_PPM + allowance * 1_000_000,
                    "sent faster than the catch-up rate between {t0} and {t1} ms"
                );
            }
        }
        assert!(
            worst <= 300 + 60,
            "a 300 ms stall left viewers {worst} ms behind"
        );
    }

    /// A destination whose own send blocks for 3.5 s is too far behind to catch up: it skips
    /// once to the next keyframe that has not waited that long, counts it, and then sends at
    /// full rate again.
    #[tokio::test(start_paused = true)]
    async fn a_writer_more_than_the_ceiling_behind_skips_once_and_recovers() {
        let (writer, stats, worst) = run_engine_and_writer(0, 60_000, &[], |track, out| {
            if track == Track::Video && out == 20_000 {
                3_500
            } else {
                0
            }
        })
        .await;
        assert_eq!(writer.catch_up_skips, 1);
        assert!(writer.skipped > 0, "the stale GOP is counted as skipped");
        assert_eq!(stats.timing_resets, 0, "the engine was never late");
        for window in (30_000..60_000).step_by(10_000) {
            let frames = writer.video_sent_between(window, window + 10_000);
            assert!(
                (245..=255).contains(&frames),
                "{frames} frames from {window} ms"
            );
        }
        assert!(
            worst <= 60,
            "viewers still {worst} ms behind after the skip"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_backlog_skip_resends_headers_and_never_rewinds_the_wire_clock() {
        let start = tokio::time::Instant::now();
        let mut timeline = WireTimeline::new();
        assert_eq!(timeline.map(Track::Video, 0, true), Some(0));
        timeline.pace(0).await;
        assert_eq!(timeline.map(Track::Audio, 0, false), Some(0));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(
            timeline.check_backlog(20, start, 5_100),
            "a 5 s wait starts a skip"
        );
        assert!(
            timeline.needs_keyframe(),
            "headers must be re-sent when re-arming"
        );
        assert!(
            !timeline.check_backlog(40, start, 5_100),
            "one skip is counted once, not per unit"
        );
        assert_eq!(timeline.map(Track::Video, 40, false), None);
        assert_eq!(timeline.map(Track::Audio, 41, false), None);
        // A keyframe that itself waited too long is stale as well.
        assert!(!timeline.check_backlog(2000, start, 5_100));
        assert_eq!(timeline.map(Track::Video, 2000, true), None);
        let fresh = tokio::time::Instant::now();
        assert!(!timeline.check_backlog(4000, fresh, 5_100));
        assert_eq!(timeline.map(Track::Video, 4000, true), Some(4000));
        timeline.pace(4000).await;
        assert_eq!(
            timeline.clock.elapsed().as_millis(),
            5000,
            "the first frame after a skip leaves at once"
        );
        timeline.audio_header_sent(Track::Audio, 4000);
        assert_eq!(timeline.map(Track::Audio, 3995, false), Some(4001));
        assert!(!timeline.needs_keyframe());
    }

    /// Real monotonic-clock/TCP evidence for writer scheduling, not live RTMP acceptance.
    #[tokio::test]
    #[ignore = "ten minute wall-clock probe; run explicitly"]
    async fn round09_stalled_destination_wall_clock_probe() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Dated report folders are immutable evidence; a rerun writes to the OS temp dir.
        let root = std::env::temp_dir().join("mora-stalled-destination-probe");
        std::fs::create_dir_all(&root).unwrap();
        eprintln!("arrival CSVs: {}", root.display());
        let start = tokio::time::Instant::now();
        let mut senders = Vec::new();
        let mut writers = Vec::new();
        let mut sinks = Vec::new();
        for name in ["healthy", "stalled"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut stream = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut peer, _) = listener.accept().await.unwrap();
            let path = root.join(format!("{name}-arrivals.csv"));
            sinks.push(tokio::spawn(async move {
                let mut csv = String::from("source_dts_ms,arrival_ms,arrival_delay_ms\n");
                let mut count = 0;
                while let Ok(dts) = peer.read_i64().await {
                    let now = start.elapsed().as_millis() as i64;
                    csv.push_str(&format!("{dts},{now},{}\n", now - dts));
                    count += 1;
                }
                std::fs::write(path, csv).unwrap();
                count
            }));
            let (tx, mut rx) = tokio::sync::mpsc::channel::<i64>(QUEUE_CAP);
            senders.push(tx);
            writers.push(tokio::spawn(async move {
                let mut timeline = WireTimeline::new();
                let mut next_stall = 2000;
                while let Some(dts) = rx.recv().await {
                    timeline.pace(dts).await;
                    if name == "stalled" && dts >= next_stall {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        next_stall += 2000;
                    }
                    stream.write_i64(dts).await.unwrap();
                }
                stream.shutdown().await.unwrap();
            }));
        }
        for dts in (0..600_000).step_by(20) {
            tokio::time::sleep_until(start + Duration::from_millis(dts as u64)).await;
            for tx in &senders {
                tx.try_send(dts).expect("bounded queue did not overflow");
            }
        }
        drop(senders);
        for writer in writers {
            writer.await.unwrap();
        }
        for sink in sinks {
            assert_eq!(sink.await.unwrap(), 30_000);
        }
    }

    /// A destination controls RTMP rejection descriptions. Before the sink-level scrub, a server
    /// could echo the publish key and have it copied into both tracing output and TargetSnapshot's
    /// UI error. Exercise both sinks with a sentinel rather than only testing a formatting helper.
    #[test]
    fn remote_errors_cannot_echo_the_stream_key_to_logs_or_status() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        const KEY: &str = "live_SENTINEL_never_log_this";

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);

        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> MakeWriter<'a> for Capture {
            type Writer = Capture;

            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(capture.clone())
            .finish();
        let status = super::TargetStatus::default();
        let hostile = anyhow::anyhow!("publish rejected; supplied key was {KEY}");

        tracing::subscriber::with_default(subscriber, || {
            super::report_target_failure(
                &status,
                "malicious.example",
                KEY,
                std::time::Duration::from_secs(1),
                &hostile,
            );
        });

        let ui_error = status
            .error()
            .expect("the UI receives a safe failure reason");
        let log = String::from_utf8(
            capture
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        )
        .unwrap();
        assert!(!ui_error.contains(KEY), "status leaked the key: {ui_error}");
        assert!(!log.contains(KEY), "tracing leaked the key: {log}");
        assert!(ui_error.contains("<redacted>"));
        assert!(log.contains("<redacted>"));
    }

    // The first keyframe of a publish maps to wire-time 0, and later frames rebase off it.
    #[test]
    fn first_keyframe_anchors_timeline_to_zero() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(0));
        assert_eq!(tl.map(Track::Video, 12_000, false), Some(2_000));
        // Audio snaps just before the keyframe; it still rebases off the same anchor.
        assert_eq!(tl.map(Track::Audio, 9_979, false), Some(0));
        assert_eq!(tl.map(Track::Audio, 11_979, false), Some(1_979));
    }

    // Nothing is emitted until the first keyframe arrives - a decoder cannot start mid-GOP.
    #[test]
    fn non_keyframe_before_first_key_is_skipped() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 5_000, false), None);
        assert!(tl.needs_keyframe());
        assert_eq!(tl.map(Track::Audio, 5_010, false), None);
        // The keyframe finally arms it.
        assert_eq!(tl.map(Track::Video, 6_000, true), Some(0));
        assert!(!tl.needs_keyframe());
    }

    // Regression: after the pump drops a GOP for a slow
    // destination, re-priming on a LATER keyframe must step the wire timeline FORWARD, not
    // rewind it to zero. Before the fix `on_gap` reset base+last_out and this keyframe
    // emitted at 0, a multi-second backward jump.
    #[test]
    fn reprime_after_gap_never_moves_backwards() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(0));
        assert_eq!(tl.map(Track::Audio, 9_979, false), Some(0));
        assert_eq!(tl.map(Track::Video, 12_000, false), Some(2_000));
        assert_eq!(tl.map(Track::Audio, 11_979, false), Some(1_979));
        assert_eq!(tl.map(Track::Video, 14_000, false), Some(4_000));

        // Pump drops the next span for this destination; the last dropped packet is at 15_000.
        tl.on_gap(15_000);
        assert!(tl.needs_keyframe());
        // A non-key frame during the hole is skipped, timeline still un-armed.
        assert_eq!(tl.map(Track::Video, 15_000, false), None);

        // Re-prime on the next keyframe: 16_000 - 10_000 = 6_000, strictly after 4_000.
        let re = tl
            .map(Track::Video, 16_000, true)
            .expect("re-primed keyframe emits");
        assert_eq!(re, 6_000);
        assert!(
            re > 4_000,
            "wire DTS must move forward across a re-prime, not rewind"
        );
        // Audio continues forward off the same anchor too.
        assert_eq!(tl.map(Track::Audio, 15_990, false), Some(5_990));
    }

    #[test]
    fn queued_keyframe_keeps_its_own_epoch_headers_for_reprime() {
        use streamshift_core::engine::OutPacket;
        let cache = super::HeaderCache::default();
        let packet = |track, kind, dts, payload: &[u8]| OutPacket {
            track,
            kind,
            dts,
            pts: dts,
            payload: payload.to_vec(),
        };
        let old_video = [0x17, 0, 0, 0, 0, 0xA1];
        let old_audio = [0xAF, 0, 0xA1];
        super::WireUnit::from_packet(
            packet(
                Track::Video,
                super::PacketKind::VideoSeqHeader,
                0,
                &old_video,
            ),
            &cache,
        );
        super::WireUnit::from_packet(
            packet(
                Track::Audio,
                super::PacketKind::AudioSeqHeader,
                0,
                &old_audio,
            ),
            &cache,
        );
        let queued = super::WireUnit::from_packet(
            packet(
                Track::Video,
                super::PacketKind::Media,
                0,
                &[0x17, 1, 0, 0, 0, 0xA1],
            ),
            &cache,
        );
        // The pump moves into the next OBS epoch before a slow writer dequeues `queued`.
        let new_video = [0x17, 0, 0, 0, 0, 0xB2];
        let new_audio = [0xAF, 0, 0xB2];
        let mut metadata = rml_rtmp::sessions::StreamMetadata::new();
        metadata.video_width = Some(1080);
        cache.put_metadata(&crate::metadata::encode(&metadata).unwrap());
        super::WireUnit::from_packet(
            packet(
                Track::Video,
                super::PacketKind::VideoSeqHeader,
                2_000,
                &new_video,
            ),
            &cache,
        );
        super::WireUnit::from_packet(
            packet(
                Track::Audio,
                super::PacketKind::AudioSeqHeader,
                2_000,
                &new_audio,
            ),
            &cache,
        );
        let current = super::WireUnit::from_packet(
            packet(
                Track::Video,
                super::PacketKind::Media,
                2_000,
                &[0x17, 1, 0, 0, 0, 0xB2],
            ),
            &cache,
        );
        let old = queued.headers.as_ref().unwrap();
        assert_eq!(old.video.as_ref().unwrap().as_ref(), old_video);
        assert_eq!(old.audio.as_ref().unwrap().as_ref(), old_audio);
        let new = current.headers.as_ref().unwrap();
        assert_eq!(new.video.as_ref().unwrap().as_ref(), new_video);
        assert_eq!(new.audio.as_ref().unwrap().as_ref(), new_audio);
        assert!(
            old.metadata.is_none(),
            "an older queued keyframe must not pick up newer metadata"
        );
        assert_eq!(new.metadata.as_ref().unwrap().video_width, Some(1080));
        cache.put(Track::Video, bytes::Bytes::from_static(&[0x17, 0]));
        assert!(
            cache.get().metadata.is_none(),
            "an epoch without metadata must not inherit it"
        );
    }

    // The bug R6 fixes: a slow destination's channel fills, so the pump drops the freshest
    // packets (a burst at a HIGHER source DTS) while older units - an intact-looking backlog
    // keyframe and its GOP - still sit queued. That backlog GOP leads straight into the
    // dropped span, so the writer must NOT re-arm on it; it has to skip past the hole and
    // re-arm only on the first keyframe at/after the drop position.
    #[test]
    fn reprime_skips_backlog_keyframe_before_the_hole() {
        let mut tl = WireTimeline::new();
        // Anchor on the first keyframe, emit one more frame of that GOP.
        assert_eq!(tl.map(Track::Video, 0, true), Some(0));
        assert_eq!(tl.map(Track::Video, 2_000, false), Some(2_000));

        // The pump dropped a burst whose last packet was at DTS 8_000.
        tl.on_gap(8_000);
        assert!(tl.needs_keyframe());

        // A backlog keyframe at 4_000 is BEFORE the hole: its GOP runs into the dropped
        // span, so it must be skipped rather than re-arm the timeline (the old positionless
        // flag re-armed here and emitted a GOP with a hole in it - visible corruption).
        assert_eq!(
            tl.map(Track::Video, 4_000, true),
            None,
            "a keyframe before the drop position must not re-arm"
        );
        // A backlog non-key in the holed GOP is skipped too.
        assert_eq!(tl.map(Track::Video, 6_000, false), None);
        // The exact drop position was itself dropped, so it is still inside the hole.
        assert_eq!(tl.map(Track::Video, 8_000, false), None);

        // The first keyframe AT/AFTER the hole re-arms and steps the wire clock forward.
        let re = tl
            .map(Track::Video, 10_000, true)
            .expect("post-hole keyframe re-primes");
        assert_eq!(re, 10_000);
        assert!(re > 2_000, "wire DTS steps forward across the skipped span");
    }

    // A second drop that lands while the writer is still re-priming must push the resume
    // point FORWARD (`on_gap` keeps the furthest hole), so a keyframe *between* the two
    // holes is not mistaken for a clean re-arm point.
    #[test]
    fn second_gap_pushes_resume_point_forward() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 0, true), Some(0));

        tl.on_gap(4_000);
        // A newer, further drop arrives before we managed to re-arm.
        tl.on_gap(9_000);

        // A keyframe between the two holes is still inside the (extended) hole: skip it.
        assert_eq!(tl.map(Track::Video, 6_000, true), None);
        // Only a keyframe past the furthest hole re-arms.
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(10_000));
    }

    // The per-track guard forces strict monotonicity when a splice re-sends a source DTS we
    // have already emitted.
    #[test]
    fn per_track_guard_forces_strict_monotonic() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(0));
        // Same source DTS again (a replay overlap) -> bumped by one, never equal/backward.
        assert_eq!(tl.map(Track::Video, 10_000, false), Some(1));
        // A frame whose rebased value would land behind is also bumped.
        assert_eq!(tl.map(Track::Video, 9_000, false), Some(2));
    }

    // Video and audio advance on independent counters; audio does not inherit video's DTS.
    #[test]
    fn tracks_are_independent() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(0));
        assert_eq!(tl.map(Track::Video, 12_000, false), Some(2_000));
        // Audio's first frame rebases off the shared anchor, not off video's last_out.
        assert_eq!(tl.map(Track::Audio, 11_000, false), Some(1_000));
    }

    // A fresh publish forgets the previous connection's anchor entirely.
    #[test]
    fn reset_reanchors_for_a_new_publish() {
        let mut tl = WireTimeline::new();
        assert_eq!(tl.map(Track::Video, 10_000, true), Some(0));
        assert_eq!(tl.map(Track::Video, 14_000, false), Some(4_000));

        tl.reset();
        assert!(tl.needs_keyframe());
        // New session's source clock can be anywhere; it anchors to 0 again.
        assert_eq!(tl.map(Track::Video, 99_000, true), Some(0));
    }

    // Reconnect backoff doubles across consecutive failures and never exceeds the cap.
    #[test]
    fn backoff_grows_then_caps() {
        use super::{grow_backoff, BACKOFF_MAX, RETRY_DELAY};
        let mut d = RETRY_DELAY;
        let mut prev = d;
        for _ in 0..20 {
            d = grow_backoff(d);
            assert!(d >= prev, "backoff must be non-decreasing");
            assert!(d <= BACKOFF_MAX, "backoff must never exceed the cap");
            prev = d;
        }
        assert_eq!(d, BACKOFF_MAX, "backoff saturates at the cap");
    }

    // Jitter stays within ±20% of the base and actually spreads, so co-dropping
    // destinations do not reconnect in lockstep.
    #[test]
    fn jitter_stays_within_bounds_and_spreads() {
        use super::with_jitter;
        use std::time::Duration;
        let base = Duration::from_secs(4);
        let base_ms = 4_000u64;
        let lo = base_ms * 8 / 10; // -20%
        let hi = base_ms * 12 / 10; // +20%
        let mut seed = 0x1234_5678_9abc_def0;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1000 {
            let j = with_jitter(base, &mut seed).as_millis() as u64;
            assert!(j >= lo && j <= hi, "jitter {j} out of [{lo},{hi}]");
            seen.insert(j);
        }
        assert!(
            seen.len() > 10,
            "jitter should spread; got {} distinct",
            seen.len()
        );
    }

    // Two destinations with different identities get different jitter sequences, which is
    // the whole point: they must not reconnect in lockstep.
    #[test]
    fn jitter_seed_differs_per_destination() {
        use super::{jitter_seed, with_jitter};
        use std::time::Duration;
        let base = Duration::from_secs(4);
        let mut a = jitter_seed("live.twitch.tv", "Twitch");
        let mut b = jitter_seed("rtmp.youtube.com", "YouTube");
        assert_ne!(a, b, "distinct destinations must seed differently");
        let sa: Vec<u128> = (0..8)
            .map(|_| with_jitter(base, &mut a).as_millis())
            .collect();
        let sb: Vec<u128> = (0..8)
            .map(|_| with_jitter(base, &mut b).as_millis())
            .collect();
        assert_ne!(
            sa, sb,
            "sequences must differ so retries are not synchronized"
        );
    }

    // The pump supervisor relies on this: dropping the guard must ABORT the wrapped task,
    // not merely detach it. Otherwise a shutdown-abort of the supervisor would leave the
    // inner pump generation running against a torn-down pool. A `Marker` held across
    // the child's await point sets a flag from its `Drop`, which only runs if the child's
    // future is actually cancelled.
    #[tokio::test]
    async fn abort_on_drop_cancels_the_wrapped_task() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let cancelled = Arc::new(AtomicBool::new(false));
        struct Marker(Arc<AtomicBool>);
        impl Drop for Marker {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let flag = cancelled.clone();
        let guard = super::AbortOnDrop(tokio::spawn(async move {
            let _m = Marker(flag);
            // Park forever; only an abort (dropping the future) ends this and runs `_m`.
            std::future::pending::<()>().await;
        }));

        // Let the child reach its await point with the marker live.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !cancelled.load(Ordering::SeqCst),
            "child should still be running before the guard drops"
        );

        drop(guard);
        // Abort is processed by the runtime asynchronously; wait for the marker.
        for _ in 0..100 {
            if cancelled.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            cancelled.load(Ordering::SeqCst),
            "dropping the guard must abort the inner task"
        );
    }

    // R11: reconcile on connection identity, not full spec equality. Renaming a destination
    // must reuse its live connection (its row `id` is stable and the writer is never torn
    // down); changing the endpoint (a new key) is a real reconnect and gets a fresh `id`.
    #[tokio::test]
    async fn rename_reuses_connection_but_key_change_reconnects() {
        use super::{EgressPool, TargetSpec};
        use streamshift_core::config::Config;
        use streamshift_core::engine::RelayEngine;

        let core = Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        };
        let shared = std::sync::Arc::new(crate::rtmp::Shared::new(RelayEngine::new(&core)));
        let pool = EgressPool::new(shared);

        // Disabled destinations exercise the reconcile path without opening a socket.
        let spec = |name: &str, url: &str| TargetSpec {
            orientation: crate::egress::Orientation::Landscape,
            id: "same-destination".into(),
            name: name.to_string(),
            url: url.to_string(),
            enabled: false,
            vod_track: false,
        };

        pool.set_targets(vec![spec("Twitch", "rtmp://live.twitch.tv/app/secretkey")])
            .await
            .unwrap();
        let id_before = pool.snapshots().await[0].id;

        // Rename only: same endpoint, new display name -> connection reused, id stable.
        pool.set_targets(vec![spec(
            "My Twitch",
            "rtmp://live.twitch.tv/app/secretkey",
        )])
        .await
        .unwrap();
        let after = pool.snapshots().await;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, id_before, "a rename must reuse the connection");
        assert_eq!(after[0].name, "My Twitch", "the new name is adopted");

        // A URL that parses to the same endpoint (explicit default port) is still the same
        // connection - a re-spelling must not force a reconnect either.
        pool.set_targets(vec![spec(
            "My Twitch",
            "rtmp://live.twitch.tv:1935/app/secretkey",
        )])
        .await
        .unwrap();
        assert_eq!(
            pool.snapshots().await[0].id,
            id_before,
            "re-spelling the same endpoint must not reconnect"
        );

        // Rotating the stream key IS a new connection: fresh id, old one gone.
        pool.set_targets(vec![spec(
            "My Twitch",
            "rtmp://live.twitch.tv/app/rotatedkey",
        )])
        .await
        .unwrap();
        assert_ne!(
            pool.snapshots().await[0].id,
            id_before,
            "a changed stream key must force a new connection"
        );

        // Upgrading the same endpoint to rtmps:// is a different wire protocol on a
        // different port. Reusing the old plaintext socket would leave the stream in the
        // clear while the UI showed a secure destination, so it must reconnect.
        let id_plain = pool.snapshots().await[0].id;
        pool.set_targets(vec![spec(
            "My Twitch",
            "rtmps://live.twitch.tv/app/rotatedkey",
        )])
        .await
        .unwrap();
        assert_ne!(
            pool.snapshots().await[0].id,
            id_plain,
            "switching rtmp:// -> rtmps:// must force a new connection"
        );
    }
}
