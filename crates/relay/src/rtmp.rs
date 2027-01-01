//! RTMP transport: a loopback ingest server (OBS → us) and one or more egress clients
//! (us → Twitch, TikTok, …), wired to the core delay engine.
//!
//! - **Ingest** binds `127.0.0.1` only, performs the RTMP handshake, authenticates the
//!   publish with the local **publish token** (rejects anything else), runs the
//!   **input guard** on the first media (rejecting Enhanced-RTMP / non-AVC / non-AAC),
//!   and feeds media into the shared engine.
//! - **Egress** lives in [`crate::egress`]: one pump drains the engine's output at 1× and
//!   fans it out to every configured destination. Stream keys are never logged.
//!
//! `rml_rtmp` handles handshake/chunk/AMF and flow-control; the transport loop and the
//! engine wiring are ours.

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use rml_rtmp::handshake::{Handshake, HandshakeProcessResult, PeerType};
use rml_rtmp::sessions::{
    ClientSessionResult, ServerSession, ServerSessionConfig, ServerSessionEvent,
    ServerSessionResult, StreamMetadata,
};
use rml_rtmp::time::RtmpTimestamp;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use streamshift_core::buffer::Track;
use streamshift_core::config::Config;
use streamshift_core::engine::{Ingest, PacketKind, RelayEngine};
use streamshift_core::flv::{self, ParseError};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex, Semaphore};

use crate::egress::{EgressPool, Losses, Orientation, TargetSnapshot, TargetSpec, MAX_TARGETS};

/// The RTMP ingest MUST bind loopback only: a local process
/// authenticates with the publish token, and nothing on the network can reach it.
/// Centralised here so a test can assert it is never `0.0.0.0`.
const INGEST_BIND_IP: std::net::Ipv4Addr = std::net::Ipv4Addr::LOCALHOST;

/// Connection-state flags the ingest/egress tasks update; the derived [`Snapshot`]
/// gives the UI a single status.
#[derive(Debug, Default, Clone)]
struct ConnState {
    /// An idle relay committed to shutdown cannot accept a new broadcast.
    quiescing: bool,
    /// Id of the connection that is currently publishing to us, if any.
    ///
    /// Tracked per connection rather than as a bare bool: the ingest is loopback, but
    /// loopback is not trusted and *anything* local can open a socket
    /// to it. A bool let a port probe or a rejected publish clear the flag on its way
    /// out, which drops the egress connection and ends the live broadcast.
    publisher: Option<u64>,
    last_publisher: u64,
    broadcast_id: u64,
    started_at: Option<Instant>,
    egress_live: bool,
    ever_published: bool,
    error: Option<String>,
    /// OBS has stopped but the delayed tail is still being sent to the destinations. The
    /// broadcast stays active until the tail has aired, the deadline passes, or the user
    /// ends it now. A publish arriving meanwhile continues this broadcast.
    draining: bool,
    drain_deadline: Option<Instant>,
    opening_hold_until: Option<Instant>,
    first_media_at: Option<Instant>,
    clean_input_end: bool,
    input_drop_seq: u64,
    last_input_end: Option<InputEnd>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEnd {
    Clean,
    Dropped,
}

/// Ids handed to ingest connections so a publish claim can be released by its owner only.
static NEXT_CONN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
// TCP connections can finish authentication out of accept order. History generations must
// follow accepted publications, including when the same socket publishes a second time.

/// A UI-facing snapshot of the live relay.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub pace_error_ms: i64,
    /// Accepted OBS input generation, retained after stop for diagnostic history.
    pub broadcast_id: u64,
    /// A broadcast is active: OBS is publishing, or its delayed tail is still airing.
    pub broadcasting: bool,
    /// OBS itself is publishing right now.
    pub obs_connected: bool,
    /// Most recent accepted publisher end, including normal stops.
    pub last_input_end: Option<InputEnd>,
    /// Abnormal publisher ends retained independently of the latest end classification.
    pub input_drop_seq: u64,
    /// Output has reached the destinations for this broadcast. Before that, viewers see
    /// nothing and `delay_ms` is 0.
    pub output_started: bool,
    /// While OBS is publishing but output waits for the delay to fill: time until it starts.
    pub starting_in_ms: i64,
    /// While the delayed tail airs after OBS stopped: time until the broadcast ends.
    pub ending_in_ms: i64,
    pub elapsed_ms: u64,
    /// One of `waiting` / `connecting` / `starting` / `live` / `reconnecting` / `ending` /
    /// `error`.
    pub conn: &'static str,
    /// The delay viewers are getting now; 0 until output starts.
    pub delay_ms: i64,
    pub target_ms: i64,
    /// The delay the user asked for, which the next broadcast starts from.
    pub chosen_ms: i64,
    /// Set while this broadcast runs at less than `chosen_ms` because its bitrate leaves no
    /// room for more: the delay it was lowered to.
    pub lowered_to_ms: Option<i64>,
    /// The deepest delay the ring can currently satisfy. While a large target is still
    /// being reached this climbs at 1× toward `target_ms` even though `delay_ms` stays
    /// flat at the capped value; the UI reads it to show "building buffer" progress.
    pub reachable_ms: i64,
    pub buffered_bytes: u64,
    /// Measured keyframe interval of what OBS is sending, in ms; `0` until two keyframes have
    /// arrived. Surfaced so the app can warn about a GOP long enough to hurt splice granularity
    /// or make Twitch disable the SOURCE quality option - Mora reports it, it
    /// never changes the stream.
    pub observed_gop_ms: i64,
    /// Ring capacity in bytes, so occupancy can be shown as a fraction.
    pub capacity_bytes: u64,
    pub achievable_max_delay_ms: i64,
    pub input_bytes_per_sec: u64,
    /// Monotonic age of the latest video packet, while OBS is connected.
    pub last_video_age_ms: Option<u64>,
    // ---- quality counters ----
    //
    // These were already computed every ~5 s and logged by the egress pump; the Health
    // screen is why they now cross into the UI as well. All are cumulative for the life of
    // the engine, so the app records *changes* rather than showing raw totals.
    /// Eviction forced a hard cut because the tail GOP overtook the read cursor.
    /// Every one of these is a visible discontinuity for viewers.
    pub forced_cuts: u64,
    /// Times output fell more than the catch-up ceiling behind its 1x schedule and restarted
    /// from there with media waiting, and the lateness those restarts added to the delay.
    /// Each adds its lateness to what viewers get; drift correction takes it back at no more
    /// than 0.2 %, and setting the delay again removes it at once.
    pub timing_resets: u64,
    pub timing_reset_ms: u64,
    /// How regularly the pump ran while egress was live this broadcast.
    pub pump_cadence: crate::egress::CadenceSummary,
    pub error: Option<String>,
}

impl Default for Snapshot {
    /// What the UI sees while no relay is running: `waiting`, with every measurement zero.
    ///
    /// The Health screen renders this as an **empty state**, never as readings. A stopped
    /// relay has measured nothing, and a row of zeros - "0 dropped, 0 forced cuts" - would
    /// read as a clean bill of health for a stream that is not running.
    fn default() -> Self {
        Snapshot {
            pace_error_ms: 0,
            broadcast_id: 0,
            broadcasting: false,
            obs_connected: false,
            last_input_end: None,
            input_drop_seq: 0,
            output_started: false,
            starting_in_ms: 0,
            ending_in_ms: 0,
            elapsed_ms: 0,
            conn: "waiting",
            delay_ms: 0,
            target_ms: 0,
            chosen_ms: 0,
            lowered_to_ms: None,
            reachable_ms: 0,
            buffered_bytes: 0,
            observed_gop_ms: 0,
            capacity_bytes: 0,
            achievable_max_delay_ms: 0,
            input_bytes_per_sec: 0,
            last_video_age_ms: None,
            forced_cuts: 0,
            timing_resets: 0,
            timing_reset_ms: 0,
            pump_cadence: crate::egress::CadenceSummary::default(),
            error: None,
        }
    }
}

/// Reconstructs a monotonic, wrap-free DTS from RTMP's 32-bit chunk timestamp.
///
/// RTMP timestamps are unsigned 32-bit milliseconds and wrap back to 0 roughly every
/// 49.7 days; the ring and engine require a strictly advancing `i64` DTS and explicitly
/// delegate the unwrap to the transport layer (`buffer.rs` module docs). State is kept per
/// track because video and audio ride independent, interleaved clocks that can cross the
/// wrap boundary at slightly different moments - a single shared cursor would mis-unwrap
/// the track that has not wrapped yet. Reset at the start of every publish session.
#[derive(Default)]
struct TsUnwrap([TrackUnwrap; Track::COUNT]);

#[derive(Default, Clone, Copy)]
struct TrackUnwrap {
    /// Previous raw 32-bit timestamp on this track, or `None` before the first packet.
    prev: Option<u32>,
    /// Accumulated wrap epochs (each `2^32` ms) to add to a raw value.
    epoch: i64,
    /// The last media packet's timestamp and arrival, for [`TsUnwrap::jump`].
    last_media: Option<(i64, Instant)>,
    jump_logged: Option<Instant>,
    jumps_unlogged: u64,
}

impl TsUnwrap {
    /// Map a raw wrapping timestamp to a monotonic `i64`. A drop of more than `2^31` from
    /// the previous value on the same track is read as a wrap past `0xFFFF_FFFF`, not a real
    /// backward jump, and adds one `2^32` epoch. Smaller backward jitter is left to the
    /// per-track monotonic clamp downstream (`timestamp.rs`).
    fn unwrap(&mut self, track: Track, raw: u32) -> i64 {
        let t = &mut self.0[track.index()];
        if let Some(prev) = t.prev {
            if prev > raw && prev - raw > (1u32 << 31) {
                t.epoch += 1i64 << 32;
            }
        }
        t.prev = Some(raw);
        t.epoch + i64::from(raw)
    }

    /// Report a media timestamp that moved more than [`JUMP_MS`] away from the wall clock
    /// since the previous packet of its track: forward further than the time that passed, or
    /// back. Diagnostic only; the timestamp itself is used unchanged. A pause in the input is
    /// not a jump, because its timestamps do not run ahead of the clock.
    fn jump(&mut self, track: Track, dts: i64, now: Instant) -> Option<TimestampJump> {
        let t = &mut self.0[track.index()];
        let (last_dts, last_at) = t.last_media.replace((dts, now))?;
        let moved_ms = dts - last_dts;
        let elapsed_ms = now.saturating_duration_since(last_at).as_millis() as i64;
        if moved_ms >= -JUMP_MS && moved_ms - elapsed_ms <= JUMP_MS {
            return None;
        }
        // A broken encoder can jump on every packet: keep it from flooding the log.
        if t.jump_logged
            .is_some_and(|at| now.saturating_duration_since(at) < JUMP_LOG_EVERY)
        {
            t.jumps_unlogged += 1;
            return None;
        }
        t.jump_logged = Some(now);
        Some(TimestampJump {
            moved_ms,
            elapsed_ms,
            unlogged: std::mem::take(&mut t.jumps_unlogged),
        })
    }
}

/// How far a media timestamp may stray from the wall clock before it is logged as a jump.
const JUMP_MS: i64 = 2_000;
/// At most one jump per track is logged in this time; the next line counts the rest.
const JUMP_LOG_EVERY: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
struct TimestampJump {
    moved_ms: i64,
    elapsed_ms: i64,
    unlogged: u64,
}

/// Shared engine + monotonic clock base + connection state.
pub struct Shared {
    broadcast: Arc<std::sync::Mutex<crate::broadcast::Broadcast>>,
    pub(crate) orientation: Orientation,
    pub(crate) activity: Arc<tokio::sync::Notify>,
    pub(crate) pump_wakeups: std::sync::atomic::AtomicU64,
    /// How regularly the pump ran while egress was live, for this broadcast.
    pub(crate) cadence: crate::egress::PumpCadence,
    /// Serializes input epoch changes with media ingestion and pump fan-out.
    pub(crate) input_gate: Mutex<()>,
    pub engine: Mutex<RelayEngine>,
    start: Instant,
    state: Mutex<ConnState>,
    /// Latest `onMetaData` OBS sent, forwarded to every destination on (re)publish.
    pub(crate) metadata: Mutex<Option<StreamMetadata>>,
    /// Per-track 32-bit timestamp unwrap, reset each publish (see [`TsUnwrap`]).
    ts_unwrap: Mutex<TsUnwrap>,
    /// Destinations may connect for this broadcast. With a delay requested, they wait until
    /// output is about to start ([`ARM_LEAD_MS`]) instead of holding an idle publish open
    /// for the whole delay.
    egress_armed: std::sync::atomic::AtomicBool,
    /// When the last media packet was ingested; the gap a continued broadcast inserts.
    last_media_at: std::sync::Mutex<Option<Instant>>,
    last_video_at: std::sync::Mutex<Option<Instant>>,
}

/// Destinations connect this long before a delayed broadcast's output starts, so the
/// connection and handshake are done when the first packet is due.
const ARM_LEAD_MS: i64 = 5_000;
/// Extra time a drain may take beyond the buffered tail (a destination reconnecting)
/// before the broadcast is ended anyway.
const DRAIN_SLACK: Duration = Duration::from_secs(10);

impl Shared {
    pub(crate) fn new(engine: RelayEngine) -> Self {
        let armed = engine.hold_remaining_ms() <= ARM_LEAD_MS;
        Shared {
            broadcast: Arc::new(std::sync::Mutex::new(crate::broadcast::Broadcast::default())),
            orientation: Orientation::Landscape,
            activity: Arc::new(tokio::sync::Notify::new()),
            pump_wakeups: std::sync::atomic::AtomicU64::new(0),
            cadence: crate::egress::PumpCadence::default(),
            input_gate: Mutex::new(()),
            engine: Mutex::new(engine),
            start: Instant::now(),
            state: Mutex::new(ConnState::default()),
            metadata: Mutex::new(None),
            ts_unwrap: Mutex::new(TsUnwrap::default()),
            egress_armed: std::sync::atomic::AtomicBool::new(armed),
            last_media_at: std::sync::Mutex::new(None),
            last_video_at: std::sync::Mutex::new(None),
        }
    }

    /// Arm the destinations once output is within [`ARM_LEAD_MS`] of starting.
    fn maybe_arm(&self, engine: &RelayEngine) {
        use std::sync::atomic::Ordering;
        if !self.egress_armed.load(Ordering::Relaxed) && engine.hold_remaining_ms() <= ARM_LEAD_MS {
            self.egress_armed.store(true, Ordering::Relaxed);
            self.activity.notify_waiters();
        }
    }

    /// Log when the engine lowered the delay by itself since it was `before_ms`.
    pub(crate) fn log_lowered_delay(&self, before_ms: i64, engine: &RelayEngine) {
        if engine.target_delay_ms() < before_ms {
            tracing::warn!(
                input = ?self.orientation,
                from_ms = before_ms,
                to_ms = engine.target_delay_ms(),
                chosen_ms = engine.chosen_delay_ms(),
                "the bitrate leaves no room for the chosen delay; lowered it for this broadcast"
            );
        }
    }

    /// Re-decide arming after a delay change. Raising the delay before output starts can
    /// push the start back beyond [`ARM_LEAD_MS`]; the destinations then close their idle
    /// publish and reconnect shortly before the new start.
    fn rearm(&self, engine: &RelayEngine) {
        let armed = engine.output_started() || engine.hold_remaining_ms() <= ARM_LEAD_MS;
        if self
            .egress_armed
            .swap(armed, std::sync::atomic::Ordering::Relaxed)
            != armed
        {
            self.activity.notify_waiters();
        }
    }

    /// Whether destinations should be connected: a broadcast is active and its output is
    /// about to start or has started.
    pub(crate) async fn egress_wanted(&self) -> bool {
        self.egress_armed.load(std::sync::atomic::Ordering::Relaxed) && self.is_active().await
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.start.elapsed().as_millis() as i64
    }
    /// Diagnostic counter for measuring idle work without inspecting stream payloads.
    pub fn pump_wakeups(&self) -> u64 {
        self.pump_wakeups.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Record `conn` as the publishing connection. An accepted publish also clears any
    /// stale error banner: whatever went wrong before, we are ingesting again.
    async fn claim_publisher(&self, conn: u64, pool: &EgressPool) -> bool {
        let _input = self.input_gate.lock().await;
        let mut s = self.state.lock().await;
        if s.quiescing || s.publisher.is_some() {
            return false;
        }
        if s.draining {
            // OBS came back while the previous publish's delayed tail is still airing:
            // continue the same broadcast. The engine keeps the tail, sends it under its own
            // headers, then starts this publish at the same delay after a pause as long as
            // the outage - nothing is dropped and nothing airs early.
            let gap_ms = self
                .last_media_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map_or(0, |t| t.elapsed().as_millis() as i64);
            self.engine.lock().await.continue_input(gap_ms);
            *self.ts_unwrap.lock().await = TsUnwrap::default();
            s.publisher = Some(conn);
            s.clean_input_end = false;
            *self.last_video_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
            s.last_publisher = conn;
            s.draining = false;
            s.drain_deadline = None;
            s.error = None;
            tracing::info!(
                gap_ms,
                "OBS published again during the drain; continuing the broadcast"
            );
            self.activity.notify_waiters();
            return true;
        }
        // Join old writers before accepting the new input. Their queues, header cache and
        // sockets must not deliver the previous broadcast under the new codec headers.
        let old_losses = pool.session_losses().await;
        pool.reset_broadcast().await;
        {
            let mut engine = self.engine.lock().await;
            self.broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe(self.orientation, s.broadcast_id, (&engine.stats()).into());
            engine.reset_input();
            let limit = self
                .broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .joining_delay_limit();
            if let Some(limit) = limit {
                let chosen = engine.chosen_delay_ms();
                engine.set_delay_within_ms(chosen, limit);
            }
            self.egress_armed.store(
                engine.hold_remaining_ms() <= ARM_LEAD_MS,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        *self.metadata.lock().await = None;
        *self.last_video_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.ts_unwrap.lock().await = TsUnwrap::default();
        self.cadence.reset();
        let generation = crate::broadcast::next_id();
        self.broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .join(self.orientation, generation, old_losses);
        *s = ConnState {
            publisher: Some(conn),
            last_publisher: conn,
            started_at: Some(Instant::now()),
            broadcast_id: generation,
            ..ConnState::default()
        };
        self.activity.notify_waiters();
        true
    }

    /// Drop `conn`'s publish claim, returning whether it actually held one. A connection
    /// that never published cannot end someone else's broadcast.
    async fn release_publisher(&self, conn: u64) -> bool {
        let _input = self.input_gate.lock().await;
        let mut s = self.state.lock().await;
        if s.publisher == Some(conn) {
            s.publisher = None;
            s.last_input_end = Some(if s.clean_input_end {
                InputEnd::Clean
            } else {
                InputEnd::Dropped
            });
            if s.last_input_end == Some(InputEnd::Dropped) {
                s.input_drop_seq = s.input_drop_seq.saturating_add(1);
            }
            self.broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .input_ended(s.last_input_end.unwrap());
            s.clean_input_end = false;
            // The delayed tail has not aired yet. Keep the destinations publishing until it
            // has, instead of cutting the last N seconds of every delayed broadcast.
            let mut engine = self.engine.lock().await;
            engine.end_input();
            let stats = engine.stats();
            if stats.buffered_bytes > 0 || engine.output_started() {
                let now = Instant::now();
                let hold = if !engine.output_started() {
                    s.opening_hold_until = s.first_media_at.and_then(|start| {
                        start.checked_add(Duration::from_millis(
                            engine.target_delay_ms().max(0) as u64
                        ))
                    });
                    s.opening_hold_until
                        .map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
                } else {
                    Duration::ZERO
                };
                let remaining = if engine.output_started() {
                    stats.remaining_ms
                } else {
                    stats.reachable_delay_ms
                }
                .max(0) as u64;
                s.draining = true;
                s.drain_deadline =
                    Some(now + hold + Duration::from_millis(remaining) + DRAIN_SLACK);
                self.egress_armed.store(
                    hold.as_millis() <= ARM_LEAD_MS as u128,
                    std::sync::atomic::Ordering::Relaxed,
                );
                tracing::info!(
                    input = ?self.orientation,
                    remaining_ms = remaining,
                    "OBS stopped; sending the delayed tail"
                );
            } else {
                self.broadcast
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .finish(self.orientation, s.broadcast_id, (&engine.stats()).into());
                engine.reset_input();
            }
            self.activity.notify_waiters();
            true
        } else {
            false
        }
    }

    /// The streamer chose to stop: whatever publisher is connected now ends cleanly, so its
    /// release is not reported as OBS dropping out.
    async fn mark_current_input_clean(&self) {
        let mut state = self.state.lock().await;
        if state.publisher.is_some() {
            state.clean_input_end = true;
        }
    }

    async fn mark_input_clean(&self, conn: u64) {
        let mut state = self.state.lock().await;
        if state.publisher == Some(conn) {
            state.clean_input_end = true;
        }
    }

    /// End the drain: the destinations finish their publish now. Caller holds `input_gate`.
    async fn finish_drain_locked(&self, s: &mut ConnState, why: &'static str) {
        if s.draining {
            let mut engine = self.engine.lock().await;
            let counts = (&engine.stats()).into();
            self.broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(self.orientation, s.broadcast_id, counts);
            engine.reset_input();
            drop(engine);
            *self.metadata.lock().await = None;
            s.draining = false;
            s.drain_deadline = None;
            s.opening_hold_until = None;
            tracing::info!(input = ?self.orientation, why, "broadcast ended");
            self.activity.notify_waiters();
        }
    }

    /// Called by the pump: end the drain once the tail has aired or its deadline passed.
    pub(crate) async fn check_drain(&self, engine_drained: bool) {
        let mut s = self.state.lock().await;
        if !s.draining {
            return;
        }
        if engine_drained {
            self.finish_drain_locked(&mut s, "delayed tail sent").await;
        } else if s.drain_deadline.is_some_and(|d| Instant::now() >= d) {
            self.finish_drain_locked(&mut s, "drain deadline passed")
                .await;
        }
    }

    /// Caller holds input admission and the pool's target guard with no enabled recipient.
    pub(crate) async fn finish_unused_drain(&self) {
        let mut state = self.state.lock().await;
        self.finish_drain_locked(&mut state, "no enabled outputs")
            .await;
    }

    /// End the broadcast now, discarding any delayed tail still waiting to air.
    pub(crate) async fn end_now(&self) {
        let _input = self.input_gate.lock().await;
        let mut s = self.state.lock().await;
        self.finish_drain_locked(&mut s, "ended by the user").await;
    }

    /// Whether OBS is currently publishing to us.
    pub(crate) async fn is_obs(&self) -> bool {
        self.state.lock().await.publisher.is_some()
    }

    /// Whether a broadcast is active: OBS is publishing, or its delayed tail is still
    /// being sent after it stopped.
    pub(crate) async fn is_active(&self) -> bool {
        let s = self.state.lock().await;
        s.publisher.is_some() || s.draining
    }

    pub(crate) async fn is_draining(&self) -> bool {
        self.state.lock().await.draining
    }

    pub(crate) async fn refresh_opening_arming(&self) {
        let state = self.state.lock().await;
        if let Some(until) = state.opening_hold_until {
            let armed = until.saturating_duration_since(Instant::now())
                <= Duration::from_millis(ARM_LEAD_MS as u64);
            if self
                .egress_armed
                .swap(armed, std::sync::atomic::Ordering::Relaxed)
                != armed
            {
                self.activity.notify_waiters();
            }
        }
    }

    pub(crate) async fn opening_hold_ready(&self) -> bool {
        self.state
            .lock()
            .await
            .opening_hold_until
            .is_none_or(|until| Instant::now() >= until)
    }

    /// Caller owns input_gate; order control changes with the input epoch. `limit_ms` is what
    /// every input can hold right now.
    async fn set_delay_locked(&self, ms: i64, limit_ms: i64) {
        let mut state = self.state.lock().await;
        let mut engine = self.engine.lock().await;
        engine.set_delay_within_ms(ms, limit_ms);
        self.broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .limit_delay(limit_ms);
        self.rearm(&engine);
        if !engine.output_started() && state.opening_hold_until.is_some() {
            state.opening_hold_until = state.first_media_at.and_then(|start| {
                start.checked_add(Duration::from_millis(engine.target_delay_ms().max(0) as u64))
            });
            if state.draining {
                let now = Instant::now();
                let hold = state
                    .opening_hold_until
                    .map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
                state.drain_deadline = Some(
                    now + hold
                        + Duration::from_millis(engine.stats().reachable_delay_ms.max(0) as u64)
                        + DRAIN_SLACK,
                );
            }
        }
        drop(engine);
        drop(state);
        self.refresh_opening_arming().await;
    }

    /// Test-only shortcut for "OBS is / is not publishing" without a real connection.
    #[cfg(test)]
    pub(crate) async fn set_obs(&self, connected: bool) {
        let mut state = self.state.lock().await;
        if connected && state.publisher.is_none() {
            state.broadcast_id = crate::broadcast::next_id();
            state.started_at = Some(Instant::now());
            self.broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .join(self.orientation, state.broadcast_id, Losses::default());
        } else if !connected {
            let counts = (&self.engine.lock().await.stats()).into();
            self.broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(self.orientation, state.broadcast_id, counts);
        }
        state.publisher = if connected { Some(0) } else { None };
        self.activity.notify_waiters();
    }
    pub(crate) async fn set_egress_live(&self, live: bool) {
        let mut s = self.state.lock().await;
        s.egress_live = live;
        if live {
            s.ever_published = true;
            s.error = None;
        }
    }
    pub(crate) async fn set_error(&self, msg: impl Into<String>) {
        self.state.lock().await.error = Some(msg.into());
    }

    /// Build the UI snapshot from connection flags + engine stats.
    pub async fn snapshot(&self) -> Snapshot {
        let _input = self.input_gate.lock().await;
        self.snapshot_locked().await
    }

    /// Caller already owns this input's admission gate. Never acquire it recursively.
    async fn snapshot_locked(&self) -> Snapshot {
        let s = self.state.lock().await.clone();
        let (target_ms, chosen_ms, st) = {
            let e = self.engine.lock().await;
            (e.target_delay_ms(), e.chosen_delay_ms(), e.stats())
        };
        let obs_connected = s.publisher.is_some();
        let active = obs_connected || s.draining;
        let conn = if s.error.is_some() {
            "error"
        } else if s.draining {
            "ending"
        } else if obs_connected && st.hold_remaining_ms > 0 {
            "starting"
        } else if s.egress_live && obs_connected {
            "live"
        } else if obs_connected && s.ever_published {
            "reconnecting"
        } else if obs_connected {
            "connecting"
        } else {
            "waiting"
        };
        Snapshot {
            pace_error_ms: st.behind_ms,
            broadcast_id: s.broadcast_id,
            broadcasting: active,
            obs_connected,
            last_input_end: s.last_input_end,
            input_drop_seq: s.input_drop_seq,
            output_started: st.output_started,
            starting_in_ms: if obs_connected {
                st.hold_remaining_ms
            } else {
                0
            },
            ending_in_ms: if s.draining {
                if !st.output_started {
                    s.opening_hold_until.map_or(0, |until| {
                        until.saturating_duration_since(Instant::now()).as_millis() as i64
                    }) + st.reachable_delay_ms.max(0)
                } else {
                    st.remaining_ms.max(0)
                }
            } else {
                0
            },
            elapsed_ms: if active {
                s.started_at.map_or(0, |t| t.elapsed().as_millis() as u64)
            } else {
                0
            },
            conn,
            delay_ms: st.current_delay_ms,
            target_ms,
            chosen_ms,
            lowered_to_ms: (active && target_ms < chosen_ms).then_some(target_ms),
            reachable_ms: st.reachable_delay_ms,
            buffered_bytes: st.buffered_bytes,
            observed_gop_ms: st.observed_gop_ms,
            capacity_bytes: st.capacity_bytes,
            achievable_max_delay_ms: st.achievable_max_delay_ms,
            input_bytes_per_sec: st.input_bytes_per_sec,
            last_video_age_ms: if obs_connected {
                self.last_video_at
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|at| at.elapsed().as_millis() as u64)
            } else {
                None
            },
            forced_cuts: st.forced_cuts,
            timing_resets: st.timing_resets,
            timing_reset_ms: st.timing_reset_ms,
            pump_cadence: self.cadence.summary(),
            error: s.error,
        }
    }
}

/// Parsed RTMP egress target.
///
/// `key` is the destination's real stream key, so `Debug` is written by hand: a derived
/// one would print the key into any log line or panic message that formats this struct.
#[derive(Clone)]
pub struct EgressTarget {
    pub host: String,
    pub port: u16,
    pub app: String,
    pub key: String,
    /// `true` for `rtmps://`: wrap the TCP connection in TLS before the RTMP handshake.
    /// Part of the target's identity, not a display detail - see [`EgressTarget::same_endpoint`].
    pub tls: bool,
}

impl EgressTarget {
    /// The default RTMP port for a scheme. RTMPS has no port of its own in the RTMP spec;
    /// every service that offers it (Twitch, YouTube, Facebook, …) publishes it on **443**,
    /// which is also the port most likely to survive a restrictive network - the reason a
    /// streamer reaches for `rtmps://` in the first place.
    fn default_port(tls: bool) -> u16 {
        if tls {
            443
        } else {
            1935
        }
    }

    /// Whether two parsed URLs name the same live connection. The scheme is included
    /// deliberately: `rtmp://h/a/k` and `rtmps://h/a/k` differ only in a bool, but they are
    /// different wire protocols on different ports, so switching between them *must*
    /// reconnect rather than silently keep the old socket (`egress::Target::matches_connection`).
    pub fn same_endpoint(&self, other: &EgressTarget) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.app == other.app
            && self.key == other.key
            && self.tls == other.tls
    }
}

impl std::fmt::Debug for EgressTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("app", &self.app)
            .field("key", &"<redacted>")
            .field("tls", &self.tls)
            .finish()
    }
}

/// Parse `rtmp://host[:port]/app/key` or `rtmps://host[:port]/app/key` (key may contain
/// further `/` or `?query`). An omitted port follows the scheme - 1935 plain, 443 TLS - so
/// pasting a service's `rtmps://` URL dials the port it actually listens on.
pub fn parse_rtmp_url(url: &str) -> Result<EgressTarget> {
    // Check `rtmps://` first: `rtmp://` is not a prefix of it, but ordering the match on the
    // longer scheme keeps that independent of how the prefixes happen to be spelled.
    let (rest, tls) = match url.strip_prefix("rtmps://") {
        Some(rest) => (rest, true),
        None => (
            url.strip_prefix("rtmp://")
                .context("egress URL must start with rtmp:// or rtmps://")?,
            false,
        ),
    };
    let (authority, path) = rest.split_once('/').context("URL missing /app/key path")?;
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().context("bad port")?),
        None => (authority.to_string(), EgressTarget::default_port(tls)),
    };
    let (app, key) = path.split_once('/').context("URL missing stream key")?;
    if app.is_empty() || key.is_empty() {
        bail!("URL must be rtmp://host/app/key or rtmps://host/app/key");
    }
    Ok(EgressTarget {
        host,
        port,
        app: app.to_string(),
        key: key.to_string(),
        tls,
    })
}

/// Configuration for a live relay run.
pub struct RelayConfig {
    pub vertical_publish_token: Option<String>,
    pub relay_port: u16,
    pub publish_token: String,
    /// Where the delayed stream is published. One entry per service (Twitch, TikTok, …).
    pub targets: Vec<TargetSpec>,
    pub core: Config,
}

/// A running relay: shared engine + state + destinations, usable from the CLI or the
/// Tauri app. Dropping it does not stop the tasks; call [`RelayHandle::shutdown`].
pub struct RelayHandle {
    listen_addr: std::net::SocketAddr,
    pub shared: Arc<Shared>,
    vertical: Option<Arc<InputRoute>>,
    max_delay_ms: i64,
    pool: Arc<EgressPool>,
    ingest: Mutex<Option<IngestTask>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl RelayHandle {
    /// Bind the ingest server and start publishing to every destination. Must be called
    /// from within a Tokio runtime (the CLI's `#[tokio::main]` or Tauri's async runtime).
    pub async fn start(cfg: RelayConfig) -> Result<RelayHandle> {
        cfg.core.validate()?;
        if cfg.publish_token.is_empty()
            || cfg
                .vertical_publish_token
                .as_ref()
                .is_some_and(|t| t.is_empty() || ct_eq(t, &cfg.publish_token))
        {
            bail!("each input needs a distinct nonempty Mora key");
        }
        validate_target_routes(&cfg.targets, cfg.vertical_publish_token.is_some())?;
        let shared = Arc::new(Shared::new(RelayEngine::new(&cfg.core)));
        let max_delay_ms = cfg.core.max_delay_secs as i64 * 1000;

        // Validate and start the destinations *before* taking the port: a mistyped URL
        // should fail without leaving a half-open listener behind. The writers idle until
        // OBS publishes, so starting them first costs nothing.
        let pool = EgressPool::new(shared.clone());
        pool.set_targets(
            cfg.targets
                .iter()
                .filter(|t| t.orientation == Orientation::Landscape)
                .cloned()
                .collect(),
        )
        .await?;
        let vertical = if let Some(token) = cfg.vertical_publish_token {
            let shared = Arc::new(Shared {
                orientation: Orientation::Vertical,
                broadcast: shared.broadcast.clone(),
                ..Shared::new(RelayEngine::new(&cfg.core))
            });
            let pool = EgressPool::new(shared.clone());
            pool.set_targets(
                cfg.targets
                    .into_iter()
                    .filter(|t| t.orientation == Orientation::Vertical)
                    .collect(),
            )
            .await?;
            Some(Arc::new(InputRoute {
                shared,
                pool,
                token: Arc::new(token),
            }))
        } else {
            None
        };

        let listener = match TcpListener::bind((INGEST_BIND_IP, cfg.relay_port)).await {
            Ok(l) => l,
            Err(e) => {
                pool.shutdown().await;
                if let Some(v) = &vertical {
                    v.pool.shutdown().await;
                }
                return Err(e)
                    .with_context(|| format!("binding {INGEST_BIND_IP}:{}", cfg.relay_port));
            }
        };
        tracing::info!(
            ip = %INGEST_BIND_IP,
            port = cfg.relay_port,
            "ingest listening (loopback only)"
        );
        let listen_addr = listener.local_addr()?;

        let token = Arc::new(cfg.publish_token);
        let ingest = spawn_ingest_routed(
            listener,
            shared.clone(),
            pool.clone(),
            token,
            vertical.clone(),
            IngestLimits::default(),
        );
        let pump = crate::egress::spawn_pump(shared.clone(), pool.clone());
        let mut pumps = vec![pump];
        if let Some(v) = &vertical {
            pumps.push(crate::egress::spawn_pump(v.shared.clone(), v.pool.clone()));
        }

        Ok(RelayHandle {
            listen_addr,
            shared,
            vertical,
            max_delay_ms,
            pool,
            ingest: Mutex::new(Some(ingest)),
            tasks: Mutex::new(pumps),
        })
    }

    pub fn ingest_addr(&self) -> std::net::SocketAddr {
        self.listen_addr
    }

    /// Set the delay in whole seconds (clamped to `[0, max]`).
    pub async fn set_delay_secs(&self, secs: i64) {
        let _main = self.shared.input_gate.lock().await;
        let _vertical = match &self.vertical {
            Some(v) => Some(v.shared.input_gate.lock().await),
            None => None,
        };
        let mut limit = self.shared.engine.lock().await.achievable_max_delay_ms();
        if let Some(v) = &self.vertical {
            limit = limit.min(v.shared.engine.lock().await.achievable_max_delay_ms());
        }
        let ms = secs.saturating_mul(1000).clamp(0, self.max_delay_ms);
        self.shared.set_delay_locked(ms, limit).await;
        if let Some(v) = &self.vertical {
            v.shared.set_delay_locked(ms, limit).await;
        }
        tracing::info!(delay_s = secs, "delay set");
    }

    /// The longest delay this relay was started with, in whole seconds.
    pub fn max_delay_secs(&self) -> u32 {
        (self.max_delay_ms / 1000) as u32
    }

    /// Replace the destination list without interrupting the relay. Destinations that did
    /// not change keep their live connection.
    pub async fn set_targets(&self, targets: Vec<TargetSpec>) -> Result<()> {
        validate_target_routes(&targets, self.vertical.is_some())?;
        self.pool
            .set_targets(
                targets
                    .iter()
                    .filter(|t| t.orientation == Orientation::Landscape)
                    .cloned()
                    .collect(),
            )
            .await?;
        if let Some(v) = &self.vertical {
            v.pool
                .set_targets(
                    targets
                        .into_iter()
                        .filter(|t| t.orientation == Orientation::Vertical)
                        .collect(),
                )
                .await?;
        }
        Ok(())
    }

    /// Per-destination status for the UI (no URLs, no stream keys).
    pub async fn target_snapshots(&self) -> Vec<TargetSnapshot> {
        let mut rows = self.pool.snapshots().await;
        if let Some(v) = &self.vertical {
            rows.extend(v.pool.snapshots().await);
        }
        rows
    }

    /// Everything this broadcast has dropped or skipped, across every destination, including
    /// ones the user has since removed or switched off. Input admission resets the pool
    /// and transfers any losses that still belong to the enclosing broadcast.
    pub async fn session_losses(&self) -> Losses {
        let _main = self.shared.input_gate.lock().await;
        let _vertical = match &self.vertical {
            Some(v) => Some(v.shared.input_gate.lock().await),
            None => None,
        };
        let losses = self.pool.session_losses().await;
        let vertical = match &self.vertical {
            Some(v) => v.pool.session_losses().await,
            None => Losses::default(),
        };
        self.shared
            .broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .losses(losses, vertical)
    }

    /// A UI snapshot of the current relay state.
    pub async fn snapshot(&self) -> Snapshot {
        self.observations().await.0
    }

    /// One consistent read of both input epochs and the enclosing broadcast lifetime.
    pub async fn observations(&self) -> (Snapshot, Vec<(Orientation, Snapshot)>) {
        let _main = self.shared.input_gate.lock().await;
        let _vertical = match &self.vertical {
            Some(v) => Some(v.shared.input_gate.lock().await),
            None => None,
        };
        let mut inputs = vec![(Orientation::Landscape, self.shared.snapshot_locked().await)];
        if let Some(v) = &self.vertical {
            inputs.push((Orientation::Vertical, v.shared.snapshot_locked().await));
        }
        let mut session = self
            .shared
            .broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let broadcast = session.project(&inputs);
        for (orientation, snapshot) in &mut inputs {
            session.input_quality(*orientation, snapshot);
        }
        (broadcast, inputs)
    }

    /// Raw measurements retain input identity even when only one feed is present.
    pub async fn input_snapshots(&self) -> Vec<(Orientation, Snapshot)> {
        self.observations().await.1
    }

    /// Whether a broadcast is active right now: OBS is publishing, or the delayed tail of
    /// its last publish is still airing. A relay handle can exist and be listening on 1935
    /// with no publisher; that state is `false`. The updater reads this: installing a new
    /// build restarts the process, which would drop the sole OBS→services path, so it must
    /// never install while this is true.
    pub async fn is_broadcasting(&self) -> bool {
        self.shared.is_active().await
            || match &self.vertical {
                Some(v) => v.shared.is_active().await,
                None => false,
            }
    }

    /// Commit an idle relay to shutdown under the same gate that admits OBS.
    /// If a publisher or delayed tail won the race, leave the relay untouched.
    pub async fn quiesce_if_idle(&self) -> bool {
        let _input = self.shared.input_gate.lock().await;
        let mut state = self.shared.state.lock().await;
        // Hold both admission gates until the idle decision commits on both inputs.
        let _vertical_gate = match &self.vertical {
            Some(v) => Some(v.shared.input_gate.lock().await),
            None => None,
        };
        let mut vertical_state = match &self.vertical {
            Some(v) => Some(v.shared.state.lock().await),
            None => None,
        };
        if state.publisher.is_some() || state.draining {
            return false;
        }
        if vertical_state
            .as_ref()
            .is_some_and(|s| s.publisher.is_some() || s.draining)
        {
            return false;
        }
        state.quiescing = true;
        if let Some(s) = vertical_state.as_mut() {
            s.quiescing = true;
        }
        true
    }

    /// Stop taking input but let the delayed tail air, exactly as if OBS had stopped. The
    /// listener closes too, so OBS's automatic reconnect cannot restart the broadcast. The
    /// destinations finish once the tail has aired (or [`Self::end_broadcast_now`]); call
    /// [`Self::shutdown`] afterwards to release them.
    pub async fn close_ingest(&self) {
        let Some(ingest) = self.ingest.lock().await.take() else {
            return;
        };
        self.shared.mark_current_input_clean().await;
        if let Some(v) = &self.vertical {
            v.shared.mark_current_input_clean().await;
        }
        ingest.shutdown().await;
    }

    /// Whether the ingest still accepts OBS (false after [`Self::close_ingest`]).
    pub async fn accepting(&self) -> bool {
        self.ingest.lock().await.is_some()
    }

    /// End a draining broadcast now instead of waiting for its delayed tail to air. Has no
    /// effect while OBS is publishing.
    pub async fn end_broadcast_now(&self) {
        self.shared.end_now().await;
        if let Some(v) = &self.vertical {
            v.shared.end_now().await;
        }
    }

    /// Stop the relay: close and join ingest, end every destination publish cleanly, then stop
    /// the pump.
    ///
    /// This *awaits* the tasks rather than just aborting them: the caller usually
    /// restarts the relay straight away, and returning before the listener socket is
    /// actually closed makes the rebind fail with "address in use".
    pub async fn shutdown(&self) {
        // Stop accepting first, then wait for every accepted socket to close. Connection
        // handlers used to be detached tasks, so a live OBS socket survived a relay restart and
        // kept publishing into the old Shared/pool while the replacement relay waited forever.
        // IngestTask's cooperative cancellation also runs PublisherGuard's normal async release,
        // so shutdown returns only after the old relay is observably no longer publishing.
        let ingest = self.ingest.lock().await.take();
        if let Some(ingest) = ingest {
            ingest.shutdown().await;
        }
        // Stopping the relay ends the broadcast: the delayed tail does not outlive it.
        self.shared.end_now().await;
        if let Some(v) = &self.vertical {
            v.shared.end_now().await;
        }

        // With ingest joined, no old connection can enqueue more media while the destination
        // writers send their final deleteStream/FIN. `is_obs == false` also drives their ordinary
        // graceful OBS-stopped path rather than racing active input against pool teardown.
        if let Some(v) = &self.vertical {
            tokio::join!(self.pool.shutdown(), v.pool.shutdown());
        } else {
            self.pool.shutdown().await;
        }

        let tasks = std::mem::take(&mut *self.tasks.lock().await);
        for t in &tasks {
            t.abort();
        }
        for t in tasks {
            let _ = t.await;
        }
    }
}

fn validate_target_routes(targets: &[TargetSpec], vertical: bool) -> Result<()> {
    if targets.len() > MAX_TARGETS {
        bail!("at most {MAX_TARGETS} destinations are supported");
    }
    for target in targets {
        if target.id.is_empty()
            || targets.iter().filter(|t| t.id == target.id).count() != 1
            || target.name.trim().is_empty()
        {
            bail!("each destination needs a unique identity and a name");
        }
        parse_rtmp_url(&target.url)?;
        if !vertical && target.orientation == Orientation::Vertical {
            bail!("enable the vertical input before adding vertical outputs");
        }
    }
    Ok(())
}

/// One authenticated input owns its engine, metadata, connection state and writer pool.
struct InputRoute {
    shared: Arc<Shared>,
    pool: Arc<EgressPool>,
    token: Arc<String>,
}

/// Owns the accept loop and every connection it spawned. A bare Tokio `JoinHandle` detaches its
/// task when dropped, so retaining these handles is essential: an explicit relay shutdown must
/// close active OBS sockets before a same-port restart can be considered complete.
struct IngestTask {
    shutdown: watch::Sender<bool>,
    accept: tokio::task::JoinHandle<()>,
    connections: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl IngestTask {
    async fn shutdown(self) {
        // The accept loop holds its own sender clone so merely dropping RelayHandle preserves the
        // documented detach-on-drop behaviour. Only this explicit `true` requests cancellation.
        let _ = self.shutdown.send(true);

        // The accept loop registers each child before observing cancellation on its next turn.
        // Awaiting it therefore closes the spawn-vs-shutdown race before we take the registry.
        let _ = self.accept.await;

        let connections = std::mem::take(&mut *self.connections.lock().await);
        for connection in connections {
            // Each handler selects on the watch signal, drops its socket, and awaits the normal
            // publisher-claim release. Do not abort it: aborting would invoke PublisherGuard's
            // detached panic fallback and let shutdown return before the claim was cleared.
            let _ = connection.await;
        }
    }
}

/// Tunables that bound what an ingest connection can consume. The ingest is
/// loopback-bound but not loopback-*trusted* - any local process can open a
/// socket to it, so a stalled or flooding peer must not hang a task forever or exhaust
/// task slots. Production uses [`IngestLimits::default`]; tests inject tiny values to
/// drive the timeout / cap paths quickly.
#[derive(Clone, Copy)]
struct IngestLimits {
    /// Cap on concurrent ingest connections. Only one publisher is ever expected; the
    /// spare headroom absorbs port probes and an OBS reconnect overlapping the old socket.
    /// A local flood past the cap is dropped at accept, not queued.
    max_conns: usize,
    /// A connection must complete the whole RTMP handshake within this window. Bounds a
    /// slowloris peer that opens a socket and dribbles (or sends nothing).
    handshake_timeout: Duration,
    /// Absolute time after handshake to admit a publisher, regardless of read activity.
    admission_timeout: Duration,
    /// Longest silence tolerated on an established connection before it is dropped. A live
    /// publisher sends CBR media many times a second, so this only ever fires on a wedged
    /// or idle peer - never on a healthy OBS.
    read_idle_timeout: Duration,
}

impl Default for IngestLimits {
    fn default() -> Self {
        IngestLimits {
            max_conns: 16,
            handshake_timeout: Duration::from_secs(10),
            admission_timeout: Duration::from_secs(10),
            read_idle_timeout: Duration::from_secs(30),
        }
    }
}

/// Releases `conn`'s publisher claim when its connection task ends — *including on a
/// panic unwind*. `handle_ingest` parses attacker-controllable RTMP, so a
/// malformed-input panic is isolated to the one connection; but a bare post-`.await` release is
/// skipped on unwind, leaving a stale "OBS still publishing" claim that pins egress live
/// and blocks recovery. The normal path calls [`release`](Self::release) to get
/// `was_publisher` for logging and disarm the guard; anything that unwinds past that point
/// falls through to `Drop`, which frees the claim on a detached task (it cannot `.await`).
struct PublisherGuard {
    shared: Arc<Shared>,
    conn: u64,
    armed: bool,
}

impl PublisherGuard {
    fn new(shared: Arc<Shared>, conn: u64) -> Self {
        Self {
            shared,
            conn,
            armed: true,
        }
    }

    /// Normal-path release: drop the claim, disarm `Drop`, and report whether this
    /// connection actually held the claim (so the caller can log correctly).
    async fn release(mut self) -> bool {
        self.armed = false;
        self.shared.release_publisher(self.conn).await
    }
}

impl Drop for PublisherGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // We only get here on an unwind (the normal path disarmed us). `Drop` cannot
        // await, so hand the async release to the runtime; the claim is freed a beat
        // later, which is all recovery needs. `release_publisher` is a no-op for a
        // connection that never published, so this is always safe to fire.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let shared = self.shared.clone();
            let conn = self.conn;
            handle.spawn(async move {
                shared.release_publisher(conn).await;
            });
        }
    }
}

#[cfg(test)]
fn spawn_ingest(
    listener: TcpListener,
    shared: Arc<Shared>,
    pool: Arc<EgressPool>,
    token: Arc<String>,
    limits: IngestLimits,
) -> IngestTask {
    spawn_ingest_routed(listener, shared, pool, token, None, limits)
}

fn spawn_ingest_routed(
    listener: TcpListener,
    shared: Arc<Shared>,
    pool: Arc<EgressPool>,
    token: Arc<String>,
    vertical: Option<Arc<InputRoute>>,
    limits: IngestLimits,
) -> IngestTask {
    // One permit per allowed concurrent connection. Acquired *before* spawning the handler
    // (so the bound holds even under a burst) and released when that connection ends.
    let slots = Arc::new(Semaphore::new(limits.max_conns));
    let connections = Arc::new(Mutex::new(Vec::<tokio::task::JoinHandle<()>>::new()));
    let connection_registry = connections.clone();
    let (shutdown, mut shutdown_rx) = watch::channel(false);
    // Keep the channel open inside the task. Dropping IngestTask intentionally detaches the relay;
    // it must not be mistaken for an explicit shutdown request.
    let shutdown_keepalive = shutdown.clone();
    let accept = tokio::spawn(async move {
        let _shutdown_keepalive = shutdown_keepalive;
        loop {
            let accepted = tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_ok() && *shutdown_rx.borrow() {
                        break;
                    }
                    // The keepalive above makes closure unreachable during normal operation. If
                    // it ever happens without a stop value, stay alive rather than converting a
                    // dropped owner into an implicit shutdown.
                    continue;
                }
                accepted = listener.accept() => accepted,
            };

            match accepted {
                Ok((sock, peer)) => {
                    // At the cap: drop the newcomer instead of queueing it. Queueing would
                    // let a flood tie up memory waiting for a slot; dropping keeps the
                    // ingest responsive for the real publisher. `sock` closes on `continue`.
                    let permit = match slots.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => {
                            tracing::warn!(%peer, "ingest at connection cap; dropping connection");
                            continue;
                        }
                    };
                    let conn = NEXT_CONN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tracing::debug!(%peer, conn, "loopback connection accepted");
                    let s = shared.clone();
                    let p = pool.clone();
                    let t = token.clone();
                    let v = vertical.clone();
                    let mut connection_shutdown = shutdown_rx.clone();
                    let task = tokio::spawn(async move {
                        // Hold the slot for the whole connection lifetime.
                        let _permit = permit;
                        // Guarantees the publish claim is released even if `handle_ingest`
                        // panics on malformed input; the normal path disarms it.
                        let guard = PublisherGuard::new(s.clone(), conn);
                        let vertical_guard = v
                            .as_ref()
                            .map(|v| PublisherGuard::new(v.shared.clone(), conn));
                        let outcome = tokio::select! {
                            biased;
                            _ = wait_for_ingest_shutdown(&mut connection_shutdown) => None,
                            outcome = handle_ingest(sock, &s, &p, t, v.clone(), conn, limits) => Some(outcome),
                        };
                        if outcome.is_none() {
                            s.mark_input_clean(conn).await;
                            if let Some(v) = &v {
                                v.shared.mark_input_clean(conn).await;
                            }
                        }
                        // Only the connection that actually published may end the publish;
                        // anything else is a probe and must be invisible to the broadcast.
                        let was_publisher = guard.release().await;
                        let vertical_publisher = match vertical_guard {
                            Some(g) => g.release().await,
                            None => false,
                        };
                        let s = if vertical_publisher {
                            v.as_ref().unwrap().shared.clone()
                        } else {
                            s
                        };
                        let was_publisher = was_publisher || vertical_publisher;
                        match outcome {
                            None if was_publisher => {
                                tracing::info!("OBS disconnected (relay shutting down)")
                            }
                            None => {
                                tracing::debug!(conn, "connection closed (relay shutting down)")
                            }
                            Some(Ok(())) if was_publisher => tracing::info!("OBS disconnected"),
                            Some(Ok(())) => {
                                tracing::debug!(conn, "connection closed without publishing")
                            }
                            // Surface an error only for the connection that was actually
                            // feeding us. A stray socket failing its handshake is noise, and
                            // raising it would freeze the UI's delay controls.
                            Some(Err(e)) if was_publisher => {
                                tracing::warn!(error = %e, "ingest connection ended");
                                let mut state = s.state.lock().await;
                                if state.last_publisher == conn && state.publisher.is_none() {
                                    state.error = Some(e.to_string());
                                }
                            }
                            Some(Err(e)) => {
                                tracing::debug!(error = %e, conn, "stray connection ended")
                            }
                        }
                    });

                    // Finished handles are cheap to reap here and keeping only live/recent tasks
                    // prevents a long-running app that sees many probes from growing this vector
                    // without bound. The just-spawned task is registered before the accept loop
                    // can observe shutdown on its next iteration.
                    let mut registry = connection_registry.lock().await;
                    registry.retain(|connection| !connection.is_finished());
                    registry.push(task);
                }
                Err(e) => {
                    // A persistent accept() error (e.g. fd exhaustion) recurs immediately on the
                    // next iteration; without a pause this loop would busy-spin at 100% CPU and
                    // flood the log. Back off briefly so the listener recovers instead of thrashing.
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    IngestTask {
        shutdown,
        accept,
        connections,
    }
}

/// Resolve when explicit ingest shutdown is requested. A receiver that somehow loses all senders
/// while still carrying `false` stays pending: owner drop has historically detached the relay and
/// is not an implicit stop signal.
async fn wait_for_ingest_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow_and_update() {
        return;
    }
    loop {
        match shutdown.changed().await {
            Ok(()) if *shutdown.borrow_and_update() => return,
            Ok(()) => {}
            Err(_) => std::future::pending::<()>().await,
        }
    }
}

/// Run the live relay until Ctrl-C: relay + stdin delay control (CLI entry point).
pub async fn run(cfg: RelayConfig) -> Result<()> {
    let port = cfg.relay_port;
    let handle = RelayHandle::start(cfg).await?;
    tracing::info!(
        "point OBS at rtmp://127.0.0.1:{port}/live  with Stream Key = <your Mora publish token>"
    );

    // Stdin delay control: type a number of seconds (or `q` to quit).
    let stdin_handle = std::sync::Arc::new(handle);
    let ctrl = stdin_handle.clone();
    tokio::spawn(async move {
        let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
        let mut line = String::new();
        loop {
            line.clear();
            use tokio::io::AsyncBufReadExt;
            match stdin.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    let cmd = line.trim();
                    if cmd.eq_ignore_ascii_case("q") {
                        std::process::exit(0);
                    }
                    if let Ok(secs) = cmd.parse::<i64>() {
                        ctrl.set_delay_secs(secs).await;
                    } else if !cmd.is_empty() {
                        tracing::warn!("type a number of seconds (e.g. 30), or q to quit");
                    }
                }
                Err(_) => break,
            }
        }
    });

    tokio::signal::ctrl_c().await.ok();
    tracing::info!("shutting down");
    stdin_handle.shutdown().await;
    Ok(())
}

/// Write RTMP bytes to any byte sink. Generic over the stream so the ingest side (a plain
/// `TcpStream`) and the egress side (plain **or** TLS, [`crate::egress::EgressStream`]) share
/// one implementation instead of duplicating the RTMP writer per transport.
pub(crate) async fn write_bytes<S: AsyncWrite + Unpin + ?Sized>(
    stream: &mut S,
    bytes: &[u8],
) -> Result<()> {
    if !bytes.is_empty() {
        stream.write_all(bytes).await?;
    }
    Ok(())
}

/// Perform the server-side handshake, returning any bytes read past it.
pub(crate) async fn server_handshake(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut hs = Handshake::new(PeerType::Server);
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            bail!("connection closed during handshake");
        }
        match hs.process_bytes(&buf[..n])? {
            HandshakeProcessResult::InProgress { response_bytes } => {
                write_bytes(stream, &response_bytes).await?;
            }
            HandshakeProcessResult::Completed {
                response_bytes,
                remaining_bytes,
            } => {
                write_bytes(stream, &response_bytes).await?;
                return Ok(remaining_bytes);
            }
        }
    }
}

async fn handle_ingest(
    mut stream: TcpStream,
    shared: &Arc<Shared>,
    pool: &Arc<EgressPool>,
    token: Arc<String>,
    vertical: Option<Arc<InputRoute>>,
    conn: u64,
    limits: IngestLimits,
) -> Result<()> {
    // Bound the handshake: a peer that connects and then dribbles (or sends nothing) must
    // not hold the connection - and its slot - open indefinitely.
    let leftover = tokio::time::timeout(limits.handshake_timeout, server_handshake(&mut stream))
        .await
        .context("RTMP handshake timed out")??;
    let admission_deadline = tokio::time::Instant::now() + limits.admission_timeout;
    let config = ServerSessionConfig::new();
    let (mut session, initial) = ServerSession::new(config)?;
    let mut selected = Arc::new(InputRoute {
        shared: shared.clone(),
        pool: pool.clone(),
        token,
    });
    let mut admitted = tokio::time::timeout_at(admission_deadline, async {
        process_server_results(
            &mut stream,
            &mut session,
            initial,
            &mut selected,
            vertical.as_ref(),
            conn,
        )
        .await?;
        let mut admitted = false;
        if !leftover.is_empty() {
            let results = session.handle_input(&leftover)?;
            admitted = process_server_results(
                &mut stream,
                &mut session,
                results,
                &mut selected,
                vertical.as_ref(),
                conn,
            )
            .await?;
        }
        Ok::<_, anyhow::Error>(admitted)
    })
    .await
    .context("RTMP publisher admission timed out")??;

    let mut buf = [0u8; 8192];
    loop {
        let idle_deadline = tokio::time::Instant::now() + limits.read_idle_timeout;
        let deadline = if admitted {
            idle_deadline
        } else {
            idle_deadline.min(admission_deadline)
        };
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut buf)).await {
            Ok(r) => r?,
            Err(_) if !admitted && deadline == admission_deadline => {
                tracing::debug!(conn, "RTMP publisher admission expired");
                bail!("RTMP publisher admission timed out");
            }
            Err(_) => bail!(
                "ingest connection idle for {}s; dropping",
                limits.read_idle_timeout.as_secs()
            ),
        };
        if n == 0 {
            return Ok(());
        }
        let results = session.handle_input(&buf[..n])?;
        let replies = process_server_results(
            &mut stream,
            &mut session,
            results,
            &mut selected,
            vertical.as_ref(),
            conn,
        );
        if admitted {
            replies.await?;
        } else {
            admitted = tokio::time::timeout_at(admission_deadline, replies)
                .await
                .context("RTMP publisher admission timed out")??;
        }
    }
}

async fn process_server_results(
    stream: &mut TcpStream,
    session: &mut ServerSession,
    results: Vec<ServerSessionResult>,
    selected: &mut Arc<InputRoute>,
    vertical: Option<&Arc<InputRoute>>,
    conn: u64,
) -> Result<bool> {
    // FIFO, not LIFO: `rml_rtmp` returns results in wire order, and media events carry
    // the DTS ordering the ring buffer depends on ("keyframes are DTS-ascending"). Popping
    // from the back would hand the engine a reversed batch, corrupting `last_dts` and the
    // keyframe index whenever a read spans more than one message.
    let mut admitted = false;
    let mut queue: VecDeque<ServerSessionResult> = results.into();
    while let Some(result) = queue.pop_front() {
        match result {
            ServerSessionResult::OutboundResponse(packet) => {
                tokio::time::timeout(Duration::from_secs(3), write_bytes(stream, &packet.bytes))
                    .await
                    .context("RTMP response write timed out")??;
            }
            ServerSessionResult::RaisedEvent(event) => {
                let publishing =
                    matches!(&event, ServerSessionEvent::PublishStreamRequested { .. });
                if let ServerSessionEvent::PublishStreamRequested { stream_key, .. } = &event {
                    if selected.shared.state.lock().await.publisher == Some(conn) {
                        bail!("this connection already owns an input; stop it before publishing again");
                    }
                    if let Some(v) = vertical {
                        // Evaluate both comparisons. The key selects an input, never an output.
                        let main_match = ct_eq(normalize_stream_key(stream_key), &selected.token);
                        let vertical_match = ct_eq(normalize_stream_key(stream_key), &v.token);
                        if vertical_match && !main_match {
                            *selected = v.clone();
                        }
                    }
                }
                let more = handle_ingest_event(
                    session,
                    event,
                    &selected.shared,
                    &selected.pool,
                    &selected.token,
                    conn,
                )
                .await?;
                admitted |= publishing;
                queue.extend(more);
            }
            ServerSessionResult::UnhandleableMessageReceived(_) => {}
        }
    }
    Ok(admitted)
}

/// Constant-time equality for the publish-token check. Unlike the overlay token (a
/// non-secret gate), this token is the sole thing stopping any other local process from
/// hijacking egress with the user's keys, so the compare avoids leaking
/// the matched-prefix length through timing. Tokens are fixed length, so the length branch
/// leaks nothing an attacker doesn't already know.
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Normalise the stream name a broadcaster sent before comparing it to the publish token.
///
/// The token is pasted by hand into another application's "Stream Key" box, and two things
/// happen to it on the way that have nothing to do with whether the user is authorised:
///
/// * **Surrounding whitespace.** Selecting a value in a UI very often takes a trailing space
///   or newline with it. Every streaming app passes that straight through.
/// * **A query string.** `key?bandwidthtest=true` is muscle memory for anyone who has tested
///   a Twitch key, and some clients append parameters of their own. Everything after `?` is
///   RTMP-level metadata, never part of the stream name.
///
/// Rejecting those reads to the user as "my key is wrong" when it is character-for-character
/// right, and the only way to discover the difference is to inspect bytes they cannot see.
/// Nothing here widens what is accepted: the token itself must still match in full, so an
/// attacker gains nothing but the right to include a space.
fn normalize_stream_key(raw: &str) -> &str {
    raw.split('?').next().unwrap_or(raw).trim()
}

async fn handle_ingest_event(
    session: &mut ServerSession,
    event: ServerSessionEvent,
    shared: &Arc<Shared>,
    pool: &Arc<EgressPool>,
    token: &Arc<String>,
    conn: u64,
) -> Result<Vec<ServerSessionResult>> {
    match event {
        ServerSessionEvent::ConnectionRequested { request_id, .. } => {
            Ok(session.accept_request(request_id)?)
        }
        ServerSessionEvent::PublishStreamRequested {
            request_id,
            stream_key,
            ..
        } => {
            // Authenticate with the local publish token, not the Twitch key.
            if !ct_eq(normalize_stream_key(&stream_key), token) {
                tracing::warn!("rejected publish: wrong local publish token");
                let _ = session.reject_request(
                    request_id,
                    "NetStream.Publish.Denied",
                    "invalid publish token",
                );
                // A rejected local publish must not replace the live or delayed-tail
                // status with an error; it belongs to the other local process.
                if !shared.is_active().await {
                    shared
                        // Not "OBS": Streamlabs Desktop, and anything else that speaks RTMP,
                        // reaches this same path, and naming the wrong application sends the
                        // user looking in a program they are not using.
                        .set_error(
                            "Wrong Stream Key. Use the landscape Mora key in OBS Stream settings, \
                             or the vertical Mora key in Aitum Vertical. Copy the matching key from Connect OBS.",
                        )
                        .await;
                }
                bail!("unauthorized publish (bad Mora publish token)");
            }
            if !shared.claim_publisher(conn, pool).await {
                let _ = session.reject_request(
                    request_id,
                    "NetStream.Publish.BadName",
                    "Mora already has an active publisher. Stop it before starting another.",
                );
                bail!("another publisher already owns this broadcast");
            }
            tracing::info!("publish accepted (token OK)");
            Ok(session.accept_request(request_id)?)
        }
        ServerSessionEvent::VideoDataReceived {
            data, timestamp, ..
        } => {
            let _input = shared.input_gate.lock().await;
            if shared.state.lock().await.publisher != Some(conn) {
                bail!("media from a connection that does not own the publish");
            }
            ingest_media(shared, MediaMessage::Video, data, timestamp).await?;
            Ok(Vec::new())
        }
        ServerSessionEvent::AudioDataReceived {
            data, timestamp, ..
        } => {
            let _input = shared.input_gate.lock().await;
            if shared.state.lock().await.publisher != Some(conn) {
                bail!("media from a connection that does not own the publish");
            }
            ingest_media(shared, MediaMessage::Audio, data, timestamp).await?;
            Ok(Vec::new())
        }
        ServerSessionEvent::StreamMetadataChanged { metadata, .. } => {
            let _input = shared.input_gate.lock().await;
            if shared.state.lock().await.publisher != Some(conn) {
                bail!("metadata from a connection that does not own the publish");
            }
            // Capture OBS's onMetaData (resolution/fps/bitrate/codecs) so egress can
            // forward it to Twitch on publish - otherwise Twitch shows "encoder: N/A".
            let payload = crate::metadata::encode(&metadata)?;
            shared.engine.lock().await.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::Metadata,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload,
            });
            *shared.metadata.lock().await = Some(metadata);
            Ok(Vec::new())
        }
        ServerSessionEvent::PublishStreamFinished { .. } => {
            shared.mark_input_clean(conn).await;
            Ok(Vec::new())
        }
        _ => Ok(Vec::new()),
    }
}

/// Which RTMP message a media unit arrived in. An audio message holds the stream's own audio
/// or the Twitch VOD Track; the tag says which.
#[derive(Debug, Clone, Copy)]
enum MediaMessage {
    Video,
    Audio,
}

/// Parse, apply the input guard, classify, and feed one media unit into the engine.
async fn ingest_media(
    shared: &Arc<Shared>,
    message: MediaMessage,
    data: Bytes,
    timestamp: RtmpTimestamp,
) -> Result<()> {
    let parsed = match message {
        MediaMessage::Video => flv::parse_video_tag(&data).map(|v| Ingest {
            track: Track::Video,
            kind: if v.is_sequence_header() {
                PacketKind::VideoSeqHeader
            } else {
                PacketKind::Media
            },
            dts: 0,
            cts: v.composition_time,
            is_idr: v.is_idr(),
            payload: data.to_vec(),
        }),
        MediaMessage::Audio => flv::parse_audio_tag(&data).map(|a| Ingest {
            track: a.track,
            kind: if a.is_sequence_header() {
                PacketKind::AudioSeqHeader
            } else {
                PacketKind::Media
            },
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: data.to_vec(),
        }),
    };
    let mut unit = match parsed {
        Ok(unit) => unit,
        Err(ParseError::Rejected(r)) => bail!("{}", r.operator_message()),
        Err(_) => return Ok(()),
    };
    let track = unit.track;
    // Reconstruct a monotonic i64 DTS from RTMP's wrapping 32-bit chunk timestamp before the
    // packet reaches the ring, which requires an already-unwrapped timeline (`buffer.rs`).
    let dts = shared.ts_unwrap.lock().await.unwrap(track, timestamp.value);
    unit.dts = dts;
    let is_media = unit.kind == PacketKind::Media;
    if is_media {
        let jump = shared
            .ts_unwrap
            .lock()
            .await
            .jump(track, dts, Instant::now());
        if let Some(jump) = jump {
            tracing::warn!(
                input = ?shared.orientation,
                ?track,
                moved_ms = jump.moved_ms,
                elapsed_ms = jump.elapsed_ms,
                jumps_unlogged = jump.unlogged,
                "OBS timestamps jumped"
            );
        }
        shared
            .state
            .lock()
            .await
            .first_media_at
            .get_or_insert_with(Instant::now);
    }
    let mut engine = shared.engine.lock().await;
    let target_before = engine.target_delay_ms();
    engine.ingest(unit);
    shared.log_lowered_delay(target_before, &engine);
    if is_media {
        *shared
            .last_media_at
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        if track == Track::Video {
            *shared
                .last_video_at
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
    }
    shared.maybe_arm(&engine);
    Ok(())
}

pub(crate) async fn write_client_results<S: AsyncWrite + Unpin + ?Sized>(
    stream: &mut S,
    results: Vec<ClientSessionResult>,
) -> Result<()> {
    for r in results {
        if let ClientSessionResult::OutboundResponse(p) = r {
            write_bytes(stream, &p.bytes).await?;
        }
    }
    Ok(())
}

// unit: RTMP sessions over loopback with stops, republishes and holds timed by the test.
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn stopping_both_input_pools_uses_one_grace_period_and_joins_every_writer() {
        let relay = dual_relay(vec![]).await;
        let exits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        relay.pool.block_writer_for_shutdown(exits.clone()).await;
        relay
            .vertical
            .as_ref()
            .unwrap()
            .pool
            .block_writer_for_shutdown(exits.clone())
            .await;
        let began = tokio::time::Instant::now();
        relay.shutdown().await;
        let elapsed = began.elapsed();
        assert_eq!(
            exits.load(Ordering::SeqCst),
            2,
            "both owned blocked writers must actually be joined"
        );
        assert!(
            tokio::net::TcpStream::connect(relay.ingest_addr())
                .await
                .is_err(),
            "shutdown must release the ingest listener"
        );
        assert!(
            elapsed <= crate::egress::STOP_GRACE + Duration::from_millis(100),
            "independent orientation shutdowns must overlap, elapsed {elapsed:?}"
        );
    }
    #[tokio::test]
    async fn an_opening_hold_survives_republish_and_delay_changes() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let (shared, pool, pump, ingest, sink, addr) = spawn_delayed_relay(5).await;
            let mut sent = Vec::new();
            let (mut a, mut ca) = mini_obs_publish(addr, "delay").await;
            publish_realtime(&mut a, &mut ca, 5, b'A', &mut sent).await;
            let id = shared.snapshot().await.broadcast_id;
            drop((a, ca));
            while shared.is_obs().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(shared.is_draining().await);
            {
                let _gate = shared.input_gate.lock().await;
                shared.set_delay_locked(8_000, i64::MAX).await;
            }
            assert!(
                !shared.egress_wanted().await,
                "raising the hold must postpone arming"
            );
            {
                let _gate = shared.input_gate.lock().await;
                shared.set_delay_locked(3_000, i64::MAX).await;
            }
            assert!(
                shared.egress_wanted().await,
                "lowering the hold must re-arm"
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
            let (mut b, mut cb) = mini_obs_publish(addr, "delay").await;
            assert_eq!(shared.snapshot().await.broadcast_id, id);
            publish_realtime(&mut b, &mut cb, 40, b'B', &mut sent).await;
            drop((b, cb));
            assert!(wait_until(8, || sink.finished.load(Ordering::SeqCst)).await);
            let packets = sink.packets.lock().unwrap().clone();
            let arrived = sink.arrived.lock().unwrap().clone();
            let mut actual = Vec::new();
            for ((_, track, _, data), at) in packets.iter().zip(arrived.iter()) {
                if let Some(origin) = realtime_id(data) {
                    if *track == Track::Video {
                        actual.push(origin);
                    }
                    let captured = sent.iter().find(|(m, s, _)| (*m, *s) == origin).unwrap().2;
                    assert!(
                        at.duration_since(captured) >= Duration::from_millis(2900),
                        "a republish must not air any opening early"
                    );
                }
            }
            let expected: Vec<_> = (0..5)
                .map(|s| (b'A', s))
                .chain((0..40).map(|s| (b'B', s)))
                .collect();
            assert_eq!(
                actual, expected,
                "preserve both opening epochs in order, exactly once"
            );
            assert_eq!(sink.connects.load(Ordering::SeqCst), 1);
            assert_eq!(shared.snapshot().await.buffered_bytes, 0);
            ingest.shutdown().await;
            pump.abort();
            let _ = pump.await;
            pool.shutdown().await;
        })
        .await
        .expect("bounded opening republish");
    }

    #[tokio::test]
    async fn an_early_stop_waits_for_the_initial_delay_then_releases_its_buffers() {
        for vertical in [false, true] {
            tokio::time::timeout(Duration::from_secs(8), async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut target = test_target("early stop sink", listener.local_addr().unwrap());
                target.orientation = if vertical {
                    Orientation::Vertical
                } else {
                    Orientation::Landscape
                };
                let sink = spawn_capturing_sink(listener, false, true);
                let relay = dual_relay(vec![target]).await;
                relay.set_delay_secs(2).await;
                let (mut input, mut client) = mini_obs_publish(
                    relay.ingest_addr(),
                    if vertical {
                        "vertical-fixture"
                    } else {
                        "landscape-fixture"
                    },
                )
                .await;
                // OBS may finish publishing negotiation before its encoder produces media.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let began = Instant::now();
                let mut messages = vec![
                    client
                        .publish_video_data(
                            Bytes::from_static(&[0x17, 0, 0, 0, 0]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                    client
                        .publish_audio_data(
                            Bytes::from_static(&[0xAF, 0, 0x11, 0x90]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                ];
                for (dts, tag) in [(0, 1), (1000, 2)] {
                    messages.push(
                        client
                            .publish_video_data(
                                Bytes::from(vec![
                                    if dts == 0 { 0x17 } else { 0x27 },
                                    1,
                                    0,
                                    0,
                                    0,
                                    tag,
                                ]),
                                RtmpTimestamp::new(dts),
                                false,
                            )
                            .unwrap(),
                    );
                    messages.push(
                        client
                            .publish_audio_data(
                                Bytes::from(vec![0xAF, 1, tag]),
                                RtmpTimestamp::new(dts),
                                false,
                            )
                            .unwrap(),
                    );
                }
                write_client_results(&mut input, messages).await.unwrap();
                drop(input);
                while !sink.finished.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let snap = relay.snapshot().await;
                relay.shutdown().await;
                let arrived = sink.arrived.lock().unwrap();
                assert!(
                    arrived.first().unwrap().duration_since(began) >= Duration::from_millis(1800),
                    "short input must not bypass the opening delay"
                );
                let packets = sink.packets.lock().unwrap();
                let video: Vec<_> = packets
                    .iter()
                    .filter(|(_, track, _, data)| *track == Track::Video && data.get(1) == Some(&1))
                    .map(|(_, _, _, data)| *data.last().unwrap())
                    .collect();
                assert_eq!(
                    video,
                    vec![1, 2],
                    "the short recorded opening must air once and completely"
                );
                assert!(
                    !snap.broadcasting && snap.buffered_bytes == 0,
                    "a completed drain must release retained media"
                );
            })
            .await
            .expect("bounded early-stop drain");
        }
    }

    /// Mora's own Stop must behave like OBS stopping: keep the delayed tail, report a clean
    /// end (no "OBS stopped sending" alert), and refuse OBS's automatic reconnect.
    #[tokio::test]
    async fn close_ingest_keeps_the_tail_ends_cleanly_and_refuses_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = test_target("Waiting recipient", listener.local_addr().unwrap());
        let relay = dual_relay(vec![target]).await;
        relay.set_delay_secs(8).await;
        let (mut input, mut client) =
            mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
        write_client_results(
            &mut input,
            vec![
                client
                    .publish_video_data(
                        Bytes::from_static(&[0x17, 0, 0, 0, 0]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
                client
                    .publish_audio_data(
                        Bytes::from_static(&[0xAF, 0, 0x11, 0x90]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
                client
                    .publish_video_data(
                        Bytes::from_static(&[0x17, 1, 0, 0, 0, 1]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
            ],
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while relay.snapshot().await.buffered_bytes == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(relay.accepting().await);
        tokio::time::timeout(Duration::from_secs(5), relay.close_ingest())
            .await
            .expect("closing ingest hung with an active publisher");
        let after = relay.snapshot().await;
        let still_airing = relay.is_broadcasting().await;
        let reconnect = TcpStream::connect(relay.ingest_addr()).await;
        relay.end_broadcast_now().await;
        let ended = relay.snapshot().await;
        relay.shutdown().await;
        assert!(!relay.accepting().await, "Stop must close the listener");
        assert!(!after.obs_connected, "Stop must disconnect OBS");
        assert!(
            still_airing,
            "Stop must keep the delayed tail instead of cutting it"
        );
        assert_eq!(
            after.last_input_end,
            Some(InputEnd::Clean),
            "a chosen Stop is not a drop"
        );
        assert!(
            reconnect.is_err(),
            "OBS's reconnect must not restart the broadcast"
        );
        assert!(!ended.broadcasting, "End now still ends the tail");
    }

    #[tokio::test]
    async fn stopping_during_opening_hold_keeps_the_tail_until_end_now() {
        for key in ["landscape-fixture", "vertical-fixture"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut target = test_target("Waiting recipient", listener.local_addr().unwrap());
            if key == "vertical-fixture" {
                target.orientation = Orientation::Vertical;
            }
            let relay = dual_relay(vec![target]).await;
            relay.set_delay_secs(8).await;
            let (mut input, mut client) = mini_obs_publish(relay.ingest_addr(), key).await;
            write_client_results(
                &mut input,
                vec![
                    client
                        .publish_video_data(
                            Bytes::from_static(&[0x17, 0, 0, 0, 0]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                    client
                        .publish_audio_data(
                            Bytes::from_static(&[0xAF, 0, 0x11, 0x90]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                    client
                        .publish_video_data(
                            Bytes::from_static(&[0x17, 1, 0, 0, 0, 1]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                    client
                        .publish_audio_data(
                            Bytes::from_static(&[0xAF, 1, 1]),
                            RtmpTimestamp::new(0),
                            false,
                        )
                        .unwrap(),
                ],
            )
            .await
            .unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while relay.snapshot().await.buffered_bytes == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(input);
            tokio::time::timeout(Duration::from_secs(2), async {
                while relay.snapshot().await.obs_connected {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let retained = relay.is_broadcasting().await;
            let refuses_idle = !relay.quiesce_if_idle().await;
            relay.end_broadcast_now().await;
            let after = relay.snapshot().await;
            relay.shutdown().await;
            assert!(
                retained && refuses_idle,
                "a recorded opening must drain rather than disappear when OBS stops"
            );
            assert!(
                !after.broadcasting && after.buffered_bytes == 0,
                "End now must release ended media buffers"
            );
        }
    }

    async fn publish_cbr_fixture(
        mut stream: TcpStream,
        mut client: ClientSession,
        marker: u8,
        origin: Instant,
    ) {
        let mut metadata = StreamMetadata::new();
        metadata.video_width = Some(if marker == b'L' { 1920 } else { 1080 });
        metadata.video_height = Some(if marker == b'L' { 1080 } else { 1920 });
        write_client_results(
            &mut stream,
            vec![
                client.publish_metadata(&metadata).unwrap(),
                client
                    .publish_video_data(
                        Bytes::from_static(&[0x17, 0, 0, 0, 0]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
                client
                    .publish_audio_data(
                        Bytes::from_static(&[0xAF, 0, 0x11, 0x90]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
            ],
        )
        .await
        .unwrap();
        let start = tokio::time::Instant::now();
        let (mut video, mut audio) = (0u32, 0u32);
        loop {
            let vt = video * 40;
            let at = audio * 1024 / 48;
            let (track, seq, dts) = if vt <= at {
                (Track::Video, video, vt)
            } else {
                (Track::Audio, audio, at)
            };
            if dts >= 45000 {
                break;
            }
            tokio::time::sleep_until(start + Duration::from_millis(dts.into())).await;
            let mut data = if track == Track::Video {
                vec![
                    if seq % 50 == 0 { 0x17 } else { 0x27 },
                    1,
                    0,
                    0,
                    if seq % 2 == 0 { 0 } else { 40 },
                ]
            } else {
                vec![0xAF, 1]
            };
            data.extend(seq.to_le_bytes());
            data.push(marker);
            data.extend((origin.elapsed().as_micros() as u64).to_le_bytes());
            data.resize(if track == Track::Video { 40000 } else { 427 }, 0);
            let result = if track == Track::Video {
                video += 1;
                client
                    .publish_video_data(Bytes::from(data), RtmpTimestamp::new(dts), false)
                    .unwrap()
            } else {
                audio += 1;
                client
                    .publish_audio_data(Bytes::from(data), RtmpTimestamp::new(dts), false)
                    .unwrap()
            };
            write_client_results(&mut stream, vec![result])
                .await
                .unwrap();
        }
        // Both paced publishers finish normally. Dropping a socket with unread RTMP
        // acknowledgements can turn the end of this clean-load benchmark into a TCP reset.
        write_client_results(&mut stream, client.stop_publishing().unwrap())
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(3),
            tokio::io::copy(&mut stream, &mut tokio::io::sink()),
        )
        .await
        .expect("ingest should finish after the publisher's TCP FIN")
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "45-second two-input / eight-output CBR throughput, latency and resource measurement"]
    async fn measure_two_cbr_inputs_and_eight_outputs() {
        tokio::time::timeout(Duration::from_secs(75),async{
            let mut targets=Vec::new();let mut sinks=Vec::new();
            for i in 0..8 {
                let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut target=test_target(&format!("profile-{i}"),listener.local_addr().unwrap());
                target.orientation=if i<4{Orientation::Landscape}else{Orientation::Vertical};
                targets.push(target);
                sinks.push(spawn_sampled_sink(listener,false,true,Some(24)));
            }
            let relay=dual_relay(targets).await;relay.set_delay_secs(6).await;
            let (a,ac)=mini_obs_publish(relay.ingest_addr(),"landscape-fixture").await;
            let (b,bc)=mini_obs_publish(relay.ingest_addr(),"vertical-fixture").await;
            let origin=Instant::now();
            println!("CBR_PROFILE pid={} inputs=2 video_kbps_each=8000 audio_kbps_each=160 outputs=8 source_seconds=45 requested_delay_ms=6000",std::process::id());
            let sampler=async{
                let mut latency=Vec::new();let mut peak=0;
                while origin.elapsed()<Duration::from_secs(45){
                    let begin=Instant::now();let snapshot=relay.snapshot().await;
                    let outputs=relay.target_snapshots().await;let losses=relay.session_losses().await;
                    latency.push(begin.elapsed().as_micros());peak=peak.max(snapshot.buffered_bytes);
                    assert!(
                        snapshot.error.is_none() && outputs.iter().all(|s| s.error.is_none()),
                        "dual-input sample at {:.3} s: ingest {:?}, output errors {:?}",
                        origin.elapsed().as_secs_f64(),
                        snapshot.error,
                        outputs.iter().map(|s| &s.error).collect::<Vec<_>>()
                    );
                    assert_eq!((snapshot.forced_cuts,snapshot.timing_resets,losses.dropped),(0,0,0));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                (latency,peak)
            };
            let (_,_,(mut latency,peak))=tokio::join!(publish_cbr_fixture(a,ac,b'L',origin),publish_cbr_fixture(b,bc,b'V',origin),sampler);
            while relay.is_broadcasting().await {tokio::time::sleep(Duration::from_millis(50)).await;}
            for (orientation, drained) in relay.input_snapshots().await {
                println!("CBR_DRAIN orientation={orientation:?} end={:?} ingest_error={:?}", drained.last_input_end, drained.error);
                assert_eq!(drained.last_input_end,Some(InputEnd::Clean),"both synthetic publishers must unpublish cleanly");
                assert!(drained.error.is_none(),"clean input end reported {:?}",drained.error);
            }
            assert_eq!(relay.snapshot().await.buffered_bytes, 0, "idle inputs must release their retained media");
            let mut lag=Vec::new();let mut media=0;
            for (i,sink) in sinks.iter().enumerate(){
                assert_eq!(sink.connects.load(Ordering::SeqCst),1);
                let packets=sink.packets.lock().unwrap();let arrived=sink.arrived.lock().unwrap();
                let mut per_track=[None,None];let mut video=0;
                for ((_,track,dts,data),at) in packets.iter().zip(arrived.iter()){
                    if data.get(1)!=Some(&1){continue;}
                    let (index,tag,stamp)=if *track==Track::Video{(0,9,10)}else{(1,6,7)};
                    assert_eq!(data[tag],if i<4{b'L'}else{b'V'},"orientation must remain isolated at full fan-out");
                    assert!(per_track[index].is_none_or(|last|*dts>=last));per_track[index]=Some(*dts);
                    let sent=u64::from_le_bytes(data[stamp..stamp+8].try_into().unwrap());
                    let elapsed=at.duration_since(origin).as_micros() as u64;
                    lag.push(elapsed.saturating_sub(sent) as f64/1000.0-6000.0);
                    media+=1;if index==0{video+=1;}
                }
                assert!(video>=1000,"each sink must receive sustained paced video");
            }
            latency.sort_unstable();lag.sort_by(f64::total_cmp);
            let at=|p:f64| ((latency.len()-1) as f64*p) as usize;
            let la=|p:f64| ((lag.len()-1) as f64*p) as usize;
            println!("CBR_RESULT media_tags={media} peak_ring_bytes={peak} relay_observation_p50_us={} relay_observation_p99_us={} relay_observation_max_us={} excess_delay_p50_ms={:.3} excess_delay_p99_ms={:.3} excess_delay_max_ms={:.3}",latency[at(0.5)],latency[at(0.99)],latency.last().unwrap(),lag[la(0.5)],lag[la(0.99)],lag.last().unwrap());
            assert!(latency[at(0.99)]<100000,"relay observation must remain below the 100 ms interaction budget");
            assert!(lag[la(0.99)]<500.0,"bounded scheduling/network overhead, excluding the requested delay");
            relay.shutdown().await;
        }).await.expect("bounded synthetic CBR profile");
    }

    #[tokio::test]
    #[ignore = "Explicit opt-in: real encodes from the owned disposable OBS/Aitum fixture to local sinks"]
    async fn disposable_obs_and_aitum_stream_through_both_delay_engines() {
        assert!(std::env::var("MORA_NATIVE_OBS_ACCEPTANCE").as_deref() == Ok("1"));
        let root = std::path::PathBuf::from(
            std::env::var_os("MORA_OBS_FIXTURE_DIR").expect("owned fixture root"),
        );
        assert!(root.ends_with("obs-aitum-validation"));
        tokio::time::timeout(Duration::from_secs(100), async {
            let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let landscape = test_target("native landscape sink", a.local_addr().unwrap());
            let mut vertical = test_target("native vertical sink", b.local_addr().unwrap());
            vertical.orientation = Orientation::Vertical;
            let a = spawn_capturing_sink(a, false, true);
            let b = spawn_capturing_sink(b, false, true);
            let relay = dual_relay(vec![landscape, vertical]).await;
            relay.set_delay_secs(4).await;
            std::fs::write(root.join("relay-ready.json"), format!("{{\"ingest_port\":{},\"pid\":{}}}",relay.ingest_addr().port(),std::process::id())).unwrap();
            println!("NATIVE_RELAY_READY pid={} ingest_port={} sinks=loopback",std::process::id(),relay.ingest_addr().port());
            while !relay.input_snapshots().await.iter().all(|(_,s)|s.obs_connected) { tokio::time::sleep(Duration::from_millis(50)).await; }
            let id=relay.snapshot().await.broadcast_id;
            while a.video_tags.load(Ordering::SeqCst)<30 || b.video_tags.load(Ordering::SeqCst)<30 { tokio::time::sleep(Duration::from_millis(50)).await; }
            tokio::time::sleep(Duration::from_secs(5)).await;
            relay.set_delay_secs(8).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let raised=relay.input_snapshots().await;
            assert!(raised.iter().all(|(_,s)|s.target_ms==8000&&s.error.is_none()));
            assert_eq!(relay.snapshot().await.broadcast_id,id);
            relay.set_delay_secs(0).await;
            let before=[a.video_tags.load(Ordering::SeqCst),b.video_tags.load(Ordering::SeqCst)];
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert!(a.video_tags.load(Ordering::SeqCst)>before[0]+30&&b.video_tags.load(Ordering::SeqCst)>before[1]+30,"both real encodes must continue after telemetry and delay changes");
            std::fs::write(root.join("relay-stop-ready"),b"stop the owned main OBS output now").unwrap();
            while relay.input_snapshots().await.iter().any(|(_,s)|s.obs_connected) { tokio::time::sleep(Duration::from_millis(50)).await; }
            while relay.is_broadcasting().await { tokio::time::sleep(Duration::from_millis(50)).await; }
            assert_eq!(relay.snapshot().await.broadcast_id,id,"ending one input must not split the show");
            let mut counts=Vec::new();
            for (sink,width,height) in [(&a,640,360),(&b,360,640)] {
                let md=sink.metadata.lock().unwrap();
                let md=md.as_ref().expect("real encoder metadata");
                assert_eq!((md.video_width,md.video_height),(Some(width),Some(height)));
                let packets=sink.packets.lock().unwrap();
                let mut last=[None,None];
                for (_,track,dts,data) in packets.iter() {
                    if data.get(1)!=Some(&1) {continue;}
                    let i=if *track==Track::Video{0}else{1};
                    assert!(last[i].is_none_or(|old|*dts>=old),"real encode media DTS must remain monotonic");
                    last[i]=Some(*dts);
                }
                assert!(last.iter().all(Option::is_some),"real H.264 and AAC must both reach each sink");
                counts.push((sink.video_tags.load(Ordering::SeqCst),sink.audio_tags.load(Ordering::SeqCst)));
                assert_eq!(sink.connects.load(Ordering::SeqCst),1,"delay changes must preserve the real destination socket");
            }
            relay.shutdown().await;
            println!("NATIVE_DUAL_ACCEPTANCE landscape_video={} landscape_audio={} vertical_video={} vertical_audio={} delay_changes=4,8,0 stable_broadcast=true",counts[0].0,counts[0].1,counts[1].0,counts[1].1);
        }).await.expect("bounded disposable OBS acceptance deadline");
    }

    #[tokio::test]
    async fn one_broadcast_survives_either_input_joining_and_leaving() {
        for vertical_first in [true, false] {
            let relay = dual_relay(vec![]).await;
            let first_key = if vertical_first {
                "vertical-fixture"
            } else {
                "landscape-fixture"
            };
            let second_key = if vertical_first {
                "landscape-fixture"
            } else {
                "vertical-fixture"
            };
            let (first, _) = mini_obs_publish(relay.ingest_addr(), first_key).await;
            let initial = relay.snapshot().await.broadcast_id;
            let (second, _) = mini_obs_publish(relay.ingest_addr(), second_key).await;
            let joined = relay.snapshot().await.broadcast_id;
            drop(second);
            tokio::time::timeout(Duration::from_secs(2), async {
                while relay
                    .input_snapshots()
                    .await
                    .iter()
                    .filter(|(_, s)| s.obs_connected)
                    .count()
                    != 1
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let left = relay.snapshot().await.broadcast_id;
            drop(first);
            relay.shutdown().await;
            assert_ne!(initial, 0);
            assert_eq!(
                joined, initial,
                "joining another input must not start a new broadcast"
            );
            assert_eq!(
                left, initial,
                "the surviving input must keep the same broadcast"
            );
        }
    }

    #[tokio::test]
    async fn egress_surfaces_publish_status_rejection_without_waiting_for_connect_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = test_target("rejecting fixture", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let leftover = server_handshake(&mut stream).await.unwrap();
            let (mut session, initial) = ServerSession::new(ServerSessionConfig::new()).unwrap();
            let mut queue: VecDeque<_> = initial.into();
            if !leftover.is_empty() {
                queue.extend(session.handle_input(&leftover).unwrap());
            }
            let mut buf = [0u8; 8192];
            loop {
                while let Some(item) = queue.pop_front() {
                    match item {
                        ServerSessionResult::OutboundResponse(p) => {
                            write_bytes(&mut stream, &p.bytes).await.unwrap();
                        }
                        ServerSessionResult::RaisedEvent(
                            ServerSessionEvent::ConnectionRequested { request_id, .. },
                        ) => queue.extend(session.accept_request(request_id).unwrap()),
                        ServerSessionResult::RaisedEvent(
                            ServerSessionEvent::PublishStreamRequested { request_id, .. },
                        ) => queue.extend(
                            session
                                .reject_request(
                                    request_id,
                                    "NetStream.Publish.BadName",
                                    "untrusted key echo: live_key",
                                )
                                .unwrap(),
                        ),
                        _ => {}
                    }
                }
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                queue.extend(session.handle_input(&buf[..n]).unwrap());
            }
        });
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        shared.set_obs(true).await;
        let (pool, pump) = spawn_test_egress(&shared, vec![target]).await;
        let error = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(error) = pool.snapshots().await.first().and_then(|s| s.error.clone()) {
                    break error;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        pool.shutdown().await;
        pump.abort();
        let _ = pump.await;
        server.await.unwrap();
        assert_eq!(error.unwrap(), "destination rejected the publish request");
    }
    async fn dual_relay(targets: Vec<TargetSpec>) -> RelayHandle {
        RelayHandle::start(RelayConfig {
            relay_port: 0,
            publish_token: "landscape-fixture".into(),
            vertical_publish_token: Some("vertical-fixture".into()),
            targets,
            core: Config {
                max_delay_secs: 180,
                ..Config::default()
            },
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn independent_inputs_authenticate_reject_duplicates_and_isolate_faults() {
        tokio::time::timeout(Duration::from_secs(12), async {
            let relay = dual_relay(vec![]).await;
            let addr = relay.ingest_addr();
            let (main, _) = mini_obs_publish(addr, " landscape-fixture?bandwidthtest=true ").await;
            let rows = relay.input_snapshots().await;
            assert!(rows[0].1.obs_connected);
            assert!(
                !rows[1].1.obs_connected,
                "vertical outputs must wait for their own key"
            );
            let (mut vertical, mut client) =
                mini_obs_publish(addr, " vertical-fixture?test=1").await;
            for token in ["landscape-fixture", "vertical-fixture", "unknown-fixture"] {
                mini_obs_publish_expect_reject(addr, token).await.unwrap();
            }
            assert!(relay
                .input_snapshots()
                .await
                .iter()
                .all(|(_, s)| s.obs_connected && s.error.is_none()));
            relay.set_delay_secs(30).await;
            assert!(relay
                .input_snapshots()
                .await
                .iter()
                .all(|(_, s)| s.target_ms == 30_000));
            assert!(!relay.quiesce_if_idle().await);

            // Enhanced/multitrack rejection on the vertical socket must leave main alive.
            write_client_results(
                &mut vertical,
                vec![client
                    .publish_video_data(
                        Bytes::from_static(&[0x90, 0, 0, 0, 0]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap()],
            )
            .await
            .unwrap();
            loop {
                let rows = relay.input_snapshots().await;
                if !rows[1].1.obs_connected {
                    assert!(rows[0].1.obs_connected);
                    assert!(rows[1]
                        .1
                        .error
                        .as_ref()
                        .is_some_and(|e| e.contains("Enhanced")));
                    break;
                }
                tokio::task::yield_now().await;
            }
            let (_replacement, _) = mini_obs_publish(addr, "vertical-fixture").await;
            let v = relay.vertical.as_ref().unwrap().shared.clone();
            let conn = v.state.lock().await.publisher.unwrap();
            let fault = tokio::spawn(async move {
                let _guard = PublisherGuard::new(v, conn);
                panic!("synthetic vertical connection failure");
            });
            assert!(fault.await.unwrap_err().is_panic());
            while relay.vertical.as_ref().unwrap().shared.is_obs().await {
                tokio::task::yield_now().await;
            }
            assert!(relay.shared.is_obs().await);
            drop(main);
            relay.shutdown().await;
            assert!(!relay.is_broadcasting().await);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn unused_vertical_input_does_not_keep_a_landscape_broadcast_ending() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target = test_target("Landscape", listener.local_addr().unwrap());
            let sink = spawn_capturing_sink(listener, false, true);
            let relay = dual_relay(vec![target]).await;
            relay.set_delay_secs(0).await;
            let (mut main, mut main_client) =
                mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
            let (mut vertical, mut vertical_client) =
                mini_obs_publish(relay.ingest_addr(), "vertical-fixture").await;
            let mut main_sent = Vec::new();
            let mut vertical_sent = Vec::new();
            tokio::join!(
                publish_realtime(&mut main, &mut main_client, 10, b'L', &mut main_sent),
                publish_realtime(
                    &mut vertical,
                    &mut vertical_client,
                    10,
                    b'V',
                    &mut vertical_sent
                ),
            );
            let before = relay.input_snapshots().await;
            let unused_buffered = before[1].1.buffered_bytes;
            drop((main, vertical, main_client, vertical_client));
            let finished = tokio::time::timeout(Duration::from_secs(3), async {
                while relay.is_broadcasting().await {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            let after = relay.snapshot().await;
            let inputs = relay.input_snapshots().await;
            relay.shutdown().await;
            assert!(
                unused_buffered > 0,
                "the unrouted vertical feed was buffered while OBS was connected"
            );
            assert!(
                sink.video_tags.load(Ordering::SeqCst) > 0,
                "landscape really published to its local receiver"
            );
            assert!(
                finished.is_ok(),
                "stopping both OBS feeds must finish the show when the real output is done"
            );
            assert_eq!(after.conn, "waiting");
            assert!(!after.broadcasting && !after.obs_connected);
            assert!(inputs
                .iter()
                .all(|(_, input)| input.buffered_bytes == 0 && !input.broadcasting));
        })
        .await
        .expect("bounded two-input OBS stop");
    }

    #[tokio::test]
    async fn stopped_inputs_without_enabled_outputs_release_their_unused_buffer() {
        for orientation in [Orientation::Landscape, Orientation::Vertical] {
            for disabled_output in [false, true] {
                let mut shared = guard_shared();
                Arc::get_mut(&mut shared).unwrap().orientation = orientation;
                let pool = EgressPool::new(shared.clone());
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                if disabled_output {
                    let mut target = test_target("Disabled", listener.local_addr().unwrap());
                    target.enabled = false;
                    target.orientation = orientation;
                    pool.set_targets(vec![target]).await.unwrap();
                }
                assert!(shared.claim_publisher(7, &pool).await);
                feed_engine(&mut *shared.engine.lock().await, 3);
                let pump = crate::egress::spawn_pump(shared.clone(), pool.clone());
                let publishing = shared.snapshot().await;
                assert!(
                    publishing.obs_connected && publishing.buffered_bytes > 0,
                    "an unrouted input stays available while OBS is publishing"
                );
                shared.mark_input_clean(7).await;
                assert!(shared.release_publisher(7).await);
                let finished = tokio::time::timeout(Duration::from_secs(1), async {
                    while shared.is_active().await {
                        tokio::task::yield_now().await;
                    }
                })
                .await;
                let after = shared.snapshot().await;
                pool.shutdown().await;
                pump.abort();
                let _ = pump.await;
                assert!(finished.is_ok(),
                    "{orientation:?}: an input with no enabled output must not keep a phantom delayed tail");
                assert_eq!(after.conn, "waiting");
                assert_eq!(after.buffered_bytes, 0);
                assert_eq!(after.last_input_end, Some(InputEnd::Clean));
            }
        }
    }

    /// Both inputs of one show run at the same delay, also when the second one joins after the
    /// first one's bitrate limited it. The next show starts at the chosen delay again.
    #[tokio::test]
    async fn an_input_that_joins_a_limited_show_gets_the_same_delay() {
        let relay = dual_relay(Vec::new()).await;
        let main = relay.shared.clone();
        let vertical = relay.vertical.as_ref().unwrap();
        let (vertical, vertical_pool) = (vertical.shared.clone(), vertical.pool.clone());
        assert!(main.claim_publisher(1, &relay.pool).await);
        // What `set_delay_secs` does when one input's bitrate has room for only 4 s.
        for shared in [&main, &vertical] {
            let _gate = shared.input_gate.lock().await;
            shared.set_delay_locked(8_000, 4_000).await;
        }
        assert!(vertical.claim_publisher(2, &vertical_pool).await);
        for (input, snapshot) in relay.input_snapshots().await {
            assert_eq!(snapshot.target_ms, 4_000, "{input:?}");
            assert_eq!(snapshot.chosen_ms, 8_000, "{input:?}");
            assert_eq!(snapshot.lowered_to_ms, Some(4_000), "{input:?}");
        }
        for (shared, conn) in [(&main, 1), (&vertical, 2)] {
            shared.mark_input_clean(conn).await;
            assert!(shared.release_publisher(conn).await);
        }
        relay.end_broadcast_now().await;
        assert!(!relay.is_broadcasting().await);
        assert!(vertical.claim_publisher(3, &vertical_pool).await);
        assert_eq!(vertical.snapshot().await.target_ms, 8_000, "the next show");
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn vertical_only_input_blocks_idle_shutdown_and_drains_independently() {
        // A configured recipient must retain its tail even while it cannot connect.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut target = test_target("Vertical", listener.local_addr().unwrap());
        target.orientation = Orientation::Vertical;
        let relay = dual_relay(vec![target]).await;
        relay.set_delay_secs(2).await;
        let (vertical_socket, _) = mini_obs_publish(relay.ingest_addr(), "vertical-fixture").await;
        let rows = relay.input_snapshots().await;
        assert!(!rows[0].1.obs_connected);
        assert!(rows[1].1.obs_connected);
        assert!(relay.is_broadcasting().await);
        assert!(!relay.quiesce_if_idle().await);
        assert!(rows
            .iter()
            .all(|(_, s)| s.capacity_bytes == 256 * 1024 * 1024));
        let (main_socket, _) = mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
        let v = &relay.vertical.as_ref().unwrap().shared;
        {
            let mut engine = v.engine.lock().await;
            feed_engine(&mut engine, 3);
            let _ = engine.poll(0);
            assert!(engine.output_started());
        }
        let conn = v.state.lock().await.publisher.unwrap();
        v.mark_input_clean(conn).await;
        assert!(v.release_publisher(conn).await);
        let rows = relay.input_snapshots().await;
        assert!(rows[0].1.obs_connected);
        assert!(rows[1].1.broadcasting && !rows[1].1.obs_connected);
        assert_eq!(rows[1].1.conn, "ending");
        relay.end_broadcast_now().await;
        let rows = relay.input_snapshots().await;
        assert!(rows[0].1.obs_connected);
        assert!(!rows[1].1.broadcasting);
        assert!(!relay.quiesce_if_idle().await);
        drop((main_socket, vertical_socket));
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn metadata_arriving_after_publish_reaches_both_zero_delay_outputs() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let landscape = test_target("landscape", a.local_addr().unwrap());
            let mut vertical = test_target("vertical", b.local_addr().unwrap());
            vertical.orientation = Orientation::Vertical;
            let a = spawn_capturing_sink(a, false, true);
            let b = spawn_capturing_sink(b, false, true);
            let relay = dual_relay(vec![landscape, vertical]).await;
            let (main, mc) = mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
            let (vert, vc) = mini_obs_publish(relay.ingest_addr(), "vertical-fixture").await;
            // Deliberately let both output handshakes finish before metadata exists.
            while !relay
                .target_snapshots()
                .await
                .iter()
                .all(|s| s.state == "live")
            {
                tokio::task::yield_now().await;
            }
            for (mut stream, mut client, width, height) in
                [(main, mc, 1920, 1080), (vert, vc, 1080, 1920)]
            {
                let mut metadata = StreamMetadata::new();
                metadata.video_width = Some(width);
                metadata.video_height = Some(height);
                write_client_results(
                    &mut stream,
                    vec![
                        client.publish_metadata(&metadata).unwrap(),
                        client
                            .publish_video_data(
                                Bytes::from_static(&[0x17, 0, 0, 0, 0]),
                                RtmpTimestamp::new(0),
                                false,
                            )
                            .unwrap(),
                        client
                            .publish_audio_data(
                                Bytes::from_static(&[0xAF, 0, 0x11, 0x90]),
                                RtmpTimestamp::new(0),
                                false,
                            )
                            .unwrap(),
                        client
                            .publish_video_data(
                                Bytes::from_static(&[0x17, 1, 0, 0, 0, 1]),
                                RtmpTimestamp::new(0),
                                false,
                            )
                            .unwrap(),
                        client
                            .publish_audio_data(
                                Bytes::from_static(&[0xAF, 1, 1]),
                                RtmpTimestamp::new(0),
                                false,
                            )
                            .unwrap(),
                    ],
                )
                .await
                .unwrap();
                // Keep the publisher alive until its first IDR and metadata reach its output.
                let sink = if width == 1920 { &a } else { &b };
                assert!(
                    wait_until(5, || sink.metadata_seen.load(Ordering::SeqCst)
                        && sink.video_tags.load(Ordering::SeqCst) > 0)
                    .await
                );
                let captured = sink.metadata.lock().unwrap().clone().unwrap();
                assert_eq!(
                    (captured.video_width, captured.video_height),
                    (Some(width), Some(height))
                );
            }
            relay.shutdown().await;
        })
        .await
        .unwrap();
    }

    /// Interleaved 2 s GOPs with composition offsets and 1024/48000 s AAC frames.
    async fn publish_oriented_fixture(
        mut stream: TcpStream,
        mut client: ClientSession,
        marker: u8,
        vertical: bool,
        vod: bool,
    ) {
        let mut metadata = StreamMetadata::new();
        metadata.video_width = Some(if vertical { 1080 } else { 1920 });
        metadata.video_height = Some(if vertical { 1920 } else { 1080 });
        write_client_results(
            &mut stream,
            vec![client.publish_metadata(&metadata).unwrap()],
        )
        .await
        .unwrap();
        write_client_results(
            &mut stream,
            vec![
                client
                    .publish_video_data(
                        Bytes::from(vec![0x17, 0, 0, 0, 0, marker]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
                client
                    .publish_audio_data(
                        Bytes::from(vec![0xAF, 0, 0x11, 0x90, marker]),
                        RtmpTimestamp::new(0),
                        false,
                    )
                    .unwrap(),
            ],
        )
        .await
        .unwrap();
        let mut units = Vec::new();
        for seq in 0u32..350 {
            let mut bytes = vec![
                if seq % 50 == 0 { 0x17 } else { 0x27 },
                1,
                0,
                0,
                if seq % 2 == 1 { 40 } else { 0 },
            ];
            bytes.extend(seq.to_le_bytes());
            bytes.push(marker);
            units.push((seq * 40, Track::Video, bytes));
        }
        for seq in 0u32..657 {
            let mut bytes = vec![0xAF, 1];
            bytes.extend(seq.to_le_bytes());
            bytes.push(marker);
            units.push((seq * 1024 / 48, Track::Audio, bytes));
            if vod {
                let mut bytes = b"\x95\x01mp4a\x01".to_vec();
                bytes.extend(seq.to_le_bytes());
                bytes.push(marker);
                units.push((seq * 1024 / 48, Track::VodAudio, bytes));
            }
        }
        if vod {
            let header = Bytes::from_static(b"\x95\x00mp4a\x01\x11\x90");
            let sent = client
                .publish_audio_data(header, RtmpTimestamp::new(0), false)
                .unwrap();
            write_client_results(&mut stream, vec![sent]).await.unwrap();
        }
        units.sort_by_key(|u| u.0);
        let start = tokio::time::Instant::now();
        for (dts, track, bytes) in units {
            tokio::time::sleep_until(start + Duration::from_millis(dts.into())).await;
            let stamp = RtmpTimestamp::new(dts);
            let result = match track {
                Track::Video => client
                    .publish_video_data(Bytes::from(bytes), stamp, false)
                    .unwrap(),
                Track::Audio | Track::VodAudio => client
                    .publish_audio_data(Bytes::from(bytes), stamp, false)
                    .unwrap(),
            };
            write_client_results(&mut stream, vec![result])
                .await
                .unwrap();
        }
    }

    /// OBS's Twitch VOD Track over real sockets, through delay changes: Twitch receives it on
    /// the stream audio's own timeline, an output added mid-stream gets its header first, and
    /// every other platform receives the stream without it.
    #[tokio::test]
    async fn only_twitch_receives_the_vod_track_through_delay_changes() {
        tokio::time::timeout(Duration::from_secs(25), async {
            let mut sinks = Vec::new();
            let mut targets = Vec::new();
            for name in ["twitch", "other", "late twitch"] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut target = test_target(name, listener.local_addr().unwrap());
                target.vod_track = name != "other";
                targets.push(target);
                sinks.push(spawn_capturing_sink(listener, false, true));
            }
            let relay = dual_relay(targets[..2].to_vec()).await;
            let (obs, client) = mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
            let controls = async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                relay.set_delay_secs(3).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                relay.set_targets(targets.clone()).await.unwrap();
                tokio::time::sleep(Duration::from_secs(3)).await;
                relay.set_delay_secs(0).await;
            };
            tokio::join!(
                publish_oriented_fixture(obs, client, b'L', false, true),
                controls
            );
            assert_eq!(relay.session_losses().await.dropped, 0);
            relay.shutdown().await;

            for (sink, name) in sinks.iter().zip(["twitch", "other", "late twitch"]) {
                let packets = sink.packets.lock().unwrap();
                let mut last = 0;
                let (mut audio, mut vod, mut vod_headers) = (Vec::new(), Vec::new(), 0);
                for (_, track, dts, bytes) in packets.iter().filter(|p| p.1 == Track::Audio) {
                    assert_eq!(*track, Track::Audio);
                    assert!(*dts >= last, "{name}: audio stepped back {last} -> {dts}");
                    last = *dts;
                    if bytes[0] == 0x95 {
                        if bytes[1] == 0 {
                            vod_headers += 1;
                        } else {
                            assert!(
                                vod_headers > 0,
                                "{name}: a VOD frame came before its header"
                            );
                            vod.push((bytes[7..].to_vec(), *dts));
                        }
                    } else if bytes[1] == 1 {
                        audio.push((bytes[2..].to_vec(), *dts));
                    }
                }
                assert!(audio.len() > 100, "{name}: {} audio frames", audio.len());
                if name == "other" {
                    assert_eq!((vod.len(), vod_headers), (0, 0), "{name} got the VOD track");
                } else {
                    // The end of the stream can fall between the last pair.
                    let pairs = audio.len().min(vod.len());
                    assert!(audio.len() - pairs <= 1 && vod.len() - pairs <= 1);
                    assert_eq!(vod[..pairs], audio[..pairs], "{name}");
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn oriented_wire_outputs_keep_payloads_and_timelines_through_shared_delay_changes() {
        tokio::time::timeout(Duration::from_secs(25), async {
            let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let landscape = test_target("landscape", a.local_addr().unwrap());
            let mut vertical = test_target("vertical", b.local_addr().unwrap());
            vertical.orientation = Orientation::Vertical;
            let a = spawn_capturing_sink(a, false, true);
            let b = spawn_capturing_sink(b, false, true);
            let relay = dual_relay(vec![landscape, vertical]).await;
            // Hold long enough for metadata to precede destination handshakes.
            relay.set_delay_secs(6).await;
            let (main, mc) = mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
            let (vert, vc) = mini_obs_publish(relay.ingest_addr(), "vertical-fixture").await;
            let controls = async {
                tokio::time::sleep(Duration::from_secs(8)).await;
                relay.set_delay_secs(8).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                relay.set_delay_secs(0).await;
            };
            tokio::join!(
                publish_oriented_fixture(main, mc, b'L', false, false),
                publish_oriented_fixture(vert, vc, b'V', true, false),
                controls
            );
            relay.shutdown().await;
            for (sink, marker, width, height) in [(&a, b'L', 1920, 1080), (&b, b'V', 1080, 1920)] {
                let md = sink.metadata.lock().unwrap();
                let md = md.as_ref().unwrap();
                assert_eq!(
                    (md.video_width, md.video_height),
                    (Some(width), Some(height))
                );
                let packets = sink.packets.lock().unwrap();
                let mut last = [None, None];
                let mut video_seq = Vec::new();
                let mut latest_audio_source = None;
                for (position, (_, track, dts, bytes)) in packets.iter().enumerate() {
                    if let Some((actual, seq)) = realtime_id(bytes) {
                        assert_eq!(actual, marker, "cross-input media leak");
                        let index = if *track == Track::Video { 0 } else { 1 };
                        assert!(
                            last[index].is_none_or(|last| *dts >= last),
                            "DTS must stay monotonic per track"
                        );
                        last[index] = Some(*dts);
                        if *track == Track::Video {
                            assert_eq!(
                                bytes[4],
                                if seq % 2 == 1 { 40 } else { 0 },
                                "composition time must survive unchanged"
                            );
                            if video_seq.last().is_some_and(|prev| seq != prev + 1) {
                                assert_eq!(
                                    bytes[0], 0x17,
                                    "a splice must begin on this input's IDR"
                                );
                                // Equal-DTS audio may follow the IDR on the wire. Compare
                                // source times, not inter-track message arrival order.
                                let next_audio =
                                    packets[position + 1..].iter().find_map(|(_, t, _, b)| {
                                        (*t == Track::Audio)
                                            .then(|| realtime_id(b))
                                            .flatten()
                                            .map(|(_, s)| s * 1024 / 48)
                                    });
                                assert!(
                                    latest_audio_source
                                        .into_iter()
                                        .chain(next_audio)
                                        .any(|audio| (0..=22)
                                            .contains(&(i64::from(seq * 40) - i64::from(audio)))),
                                    "audio must snap no later than the IDR within one AAC frame"
                                );
                            }
                            video_seq.push(seq);
                        } else {
                            latest_audio_source = Some(seq * 1024 / 48);
                        }
                    }
                }
                assert!(video_seq.len() > 100);
                assert!(
                    video_seq.windows(2).any(|w| w[1] < w[0]),
                    "adding delay must replay each input"
                );
                assert!(
                    video_seq.windows(2).any(|w| w[1] > w[0] + 10),
                    "removing delay must cut each input"
                );
                assert_eq!(
                    sink.connects.load(Ordering::SeqCst),
                    1,
                    "delay changes must keep the socket"
                );
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_recovered_output_retries_its_next_drop_promptly_without_reconnecting_healthy_outputs(
    ) {
        tokio::time::timeout(Duration::from_secs(16), async {
            let healthy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let recovering_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let targets = vec![
                test_target("healthy", healthy_listener.local_addr().unwrap()),
                test_target("recovering", recovering_listener.local_addr().unwrap()),
            ];
            let healthy = spawn_capturing_sink(healthy_listener, false, false);
            let recovered = Arc::new(SinkState::default());
            let received = recovered.clone();
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
            let (retried_tx, retried_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                // Real connection failures grow the writer's interval before recovery.
                for _ in 0..2 {
                    let (socket, _) = recovering_listener.accept().await.unwrap();
                    drop(socket);
                }
                let (socket, _) = recovering_listener.accept().await.unwrap();
                sink_conn(socket, received.clone(), true).await.unwrap();
                assert!(received.video_tags.load(Ordering::SeqCst) > 0);
                let dropped = Instant::now();
                dropped_tx.send(()).unwrap();
                let (socket, _) = recovering_listener.accept().await.unwrap();
                retried_tx.send(dropped.elapsed()).unwrap();
                sink_conn(socket, received, false).await.unwrap();
            });
            let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
            shared.set_obs(true).await;
            let (pool, pump) = spawn_test_egress(&shared, targets).await;
            feed_engine(&mut *shared.engine.lock().await, 3);
            let feeder = spawn_big_feeder(shared.clone(), 6000);
            tokio::time::timeout(Duration::from_secs(9), dropped_rx)
                .await
                .unwrap()
                .unwrap();
            let before = healthy.video_tags.load(Ordering::SeqCst);
            let retry = tokio::time::timeout(Duration::from_secs(2), retried_rx).await;
            let after = healthy.video_tags.load(Ordering::SeqCst);
            feeder.abort();
            let _ = feeder.await;
            pool.shutdown().await;
            pump.abort();
            let _ = pump.await;
            server.abort();
            let _ = server.await;
            let elapsed = retry
                .expect("A previously live output must use the base retry interval")
                .unwrap();
            assert!(elapsed < Duration::from_secs(2));
            assert!(
                after > before + 5,
                "Healthy output must keep receiving actual video during recovery"
            );
            assert_eq!(healthy.connects.load(Ordering::SeqCst), 1);
        })
        .await
        .expect("Bounded reconnect lifecycle");
    }

    #[tokio::test]
    async fn vertical_output_reconnect_and_stall_leave_landscape_publishing() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let good = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let flap = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let main = test_target("landscape", good.local_addr().unwrap());
            let mut reconnect = test_target("vertical-reconnect", flap.local_addr().unwrap());
            let mut stall = test_target("vertical-stall", stalled.local_addr().unwrap());
            reconnect.orientation = Orientation::Vertical;
            stall.orientation = Orientation::Vertical;
            let good = spawn_capturing_sink(good, false, true);
            let flap = spawn_capturing_sink(flap, true, false);
            let stalled = spawn_stalling_sink(stalled);
            let relay = dual_relay(vec![main, reconnect, stall]).await;
            let (main_socket, _) = mini_obs_publish(relay.ingest_addr(), "landscape-fixture").await;
            let (vertical_socket, _) =
                mini_obs_publish(relay.ingest_addr(), "vertical-fixture").await;
            // Feed encoded synthetic GOPs through both engines with enough volume to fill
            // the silent destination's TCP window. Actual socket authentication is above.
            feed_engine(&mut *relay.shared.engine.lock().await, 3);
            feed_engine(
                &mut *relay.vertical.as_ref().unwrap().shared.engine.lock().await,
                3,
            );
            let main_feed = spawn_big_feeder(relay.shared.clone(), 6000);
            let vertical_feed =
                spawn_big_feeder(relay.vertical.as_ref().unwrap().shared.clone(), 6000);
            assert!(
                wait_until(6, || good.video_tags.load(Ordering::SeqCst) > 0
                    && stalled.connects.load(Ordering::SeqCst) > 0)
                .await
            );
            let before = good.video_tags.load(Ordering::SeqCst);
            let mut timed_out = false;
            loop {
                let rows = relay.target_snapshots().await;
                if rows.iter().any(|s| {
                    s.name == "vertical-stall"
                        && s.error.as_ref().is_some_and(|e| e.contains("stalled"))
                }) {
                    timed_out = true;
                }
                if timed_out
                    && flap.connects.load(Ordering::SeqCst) > 1
                    && good.video_tags.load(Ordering::SeqCst) > before + 20
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(good.connects.load(Ordering::SeqCst), 1);
            assert!(relay
                .input_snapshots()
                .await
                .iter()
                .all(|(_, s)| s.obs_connected && s.buffered_bytes <= s.capacity_bytes));
            main_feed.abort();
            vertical_feed.abort();
            let _ = main_feed.await;
            let _ = vertical_feed.await;
            drop((main_socket, vertical_socket));
            relay.shutdown().await;
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn idle_shutdown_and_publisher_admission_have_one_atomic_winner() {
        let relay = RelayHandle::start(RelayConfig {
            vertical_publish_token: None,
            relay_port: 0,
            publish_token: "fixture".into(),
            targets: vec![],
            core: Config::default(),
        })
        .await
        .unwrap();
        assert!(relay.quiesce_if_idle().await);
        assert!(
            !relay.shared.claim_publisher(1, &relay.pool).await,
            "an update that committed idle shutdown must refuse a new publish"
        );
        relay.shutdown().await;

        let relay = RelayHandle::start(RelayConfig {
            vertical_publish_token: None,
            relay_port: 0,
            publish_token: "fixture".into(),
            targets: vec![],
            core: Config::default(),
        })
        .await
        .unwrap();
        assert!(relay.shared.claim_publisher(1, &relay.pool).await);
        assert!(
            !relay.quiesce_if_idle().await,
            "a publisher that won admission must defer shutdown"
        );
        assert!(relay.is_broadcasting().await);
        relay.shared.release_publisher(1).await;
        relay.shutdown().await;
    }
    #[tokio::test]
    async fn snapshot_tracks_video_age_even_when_audio_is_current() {
        let shared = Shared::new(RelayEngine::new(&sink_core()));
        shared.state.lock().await.publisher = Some(1);
        *shared.last_media_at.lock().unwrap() = Some(Instant::now());
        assert_eq!(shared.snapshot().await.last_video_age_ms, None);
        *shared.last_video_at.lock().unwrap() = Some(Instant::now() - Duration::from_secs(6));
        assert!(shared.snapshot().await.last_video_age_ms.unwrap() >= 6000);
    }
    // Client-side RTMP: the tests act as a mini-OBS (ingest tests) and inspect what the
    // egress writers send. Production code in this module is server-side only.
    use rml_rtmp::sessions::{
        ClientSession, ClientSessionConfig, ClientSessionEvent, PublishRequestType,
    };
    use std::collections::HashMap;
    use std::time::Duration;

    #[test]
    fn parses_twitch_url() {
        let t = parse_rtmp_url("rtmp://jfk.contribute.live-video.net/app/live_123_abc").unwrap();
        assert_eq!(t.host, "jfk.contribute.live-video.net");
        assert_eq!(t.port, 1935);
        assert_eq!(t.app, "app");
        assert_eq!(t.key, "live_123_abc");
    }

    #[test]
    fn parses_url_with_port() {
        let t = parse_rtmp_url("rtmp://127.0.0.1:1936/live/tok").unwrap();
        assert_eq!(t.port, 1936);
        assert_eq!(t.app, "live");
        assert!(!t.tls);
    }

    // An rtmps:// URL must dial 443, not 1935. Getting this wrong is silent: the connection
    // just hangs until the connect deadline and the destination sits in a retry loop that
    // never explains why.
    #[test]
    fn rtmps_defaults_to_443_and_asks_for_tls() {
        let t = parse_rtmp_url("rtmps://live.example.com/app/live_123_abc").unwrap();
        assert!(t.tls, "rtmps:// must request TLS");
        assert_eq!(t.port, 443, "rtmps:// defaults to 443, not 1935");
        assert_eq!(t.host, "live.example.com");
        assert_eq!(t.app, "app");
        assert_eq!(t.key, "live_123_abc");
    }

    // An explicit port still wins - some services publish RTMPS on 1935.
    #[test]
    fn an_explicit_port_overrides_the_scheme_default() {
        let t = parse_rtmp_url("rtmps://live.example.com:1935/app/k").unwrap();
        assert!(t.tls);
        assert_eq!(t.port, 1935);
    }

    // The scheme is part of the connection's identity: two URLs that differ only by TLS
    // are different endpoints, so a switch between them has to force a reconnect rather
    // than be treated as a no-op edit.
    #[test]
    fn the_scheme_is_part_of_the_endpoint_identity() {
        let plain = parse_rtmp_url("rtmp://live.example.com:1935/app/k").unwrap();
        let secure = parse_rtmp_url("rtmps://live.example.com:1935/app/k").unwrap();
        assert!(!plain.same_endpoint(&secure));
        assert!(plain.same_endpoint(&parse_rtmp_url("rtmp://live.example.com/app/k").unwrap()));
        assert!(secure.same_endpoint(&secure.clone()));
    }

    // `Debug` on a target is what lands in a panic message or a `{:?}` log line, so it must
    // never carry the stream key - including now that it also reports the scheme.
    #[test]
    fn debugging_a_target_never_prints_the_key() {
        let t = parse_rtmp_url("rtmps://live.example.com/app/super_secret_key").unwrap();
        let shown = format!("{t:?}");
        assert!(!shown.contains("super_secret_key"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("tls: true"), "{shown}");
    }

    #[test]
    fn ct_eq_matches_only_identical_tokens() {
        let tok = crate::gen_publish_token();
        assert!(ct_eq(&tok, &tok.clone()));
        // One flipped character must not match.
        let mut wrong = tok.clone().into_bytes();
        wrong[10] ^= 0x01;
        assert!(!ct_eq(&tok, &String::from_utf8(wrong).unwrap()));
        // A prefix of the real token must not match (length differs).
        assert!(!ct_eq(&tok, &tok[..tok.len() - 1]));
        assert!(!ct_eq("", &tok));
    }

    #[test]
    fn timestamp_unwrap_crosses_the_32bit_boundary() {
        // A multi-hour/day broadcast crosses RTMP's 32-bit ms wrap (~49.7 days). The DTS
        // handed to the ring must keep climbing across it (`buffer.rs` contract).
        let mut u = TsUnwrap::default();
        assert_eq!(u.unwrap(Track::Video, 0xFFFF_FF00), 0xFFFF_FF00);
        // Raw drops to a tiny value: read as a wrap, so one 2^32 epoch is added.
        let after = u.unwrap(Track::Video, 0x0000_0100);
        assert_eq!(after, (1i64 << 32) + 0x0000_0100);
        assert!(
            after > 0xFFFF_FF00,
            "DTS must keep increasing across the wrap, got {after}"
        );
        // A second wrap accumulates a second epoch.
        assert_eq!(
            u.unwrap(Track::Video, 0xFFFF_FF00),
            (1i64 << 32) + 0xFFFF_FF00
        );
        assert_eq!(
            u.unwrap(Track::Video, 0x0000_0200),
            (2i64 << 32) + 0x0000_0200
        );
    }

    #[test]
    fn timestamp_unwrap_is_per_track() {
        // Video and audio interleave on independent clocks: a video wrap must not drag a
        // still-pre-wrap audio timestamp into the new epoch.
        let mut u = TsUnwrap::default();
        assert_eq!(u.unwrap(Track::Video, 0xFFFF_FF00), 0xFFFF_FF00);
        assert_eq!(u.unwrap(Track::Audio, 0xFFFF_FEF0), 0xFFFF_FEF0);
        // Video wraps.
        assert_eq!(u.unwrap(Track::Video, 0x0000_0050), (1i64 << 32) + 0x50);
        // Audio has not wrapped yet - it stays in epoch 0.
        assert_eq!(u.unwrap(Track::Audio, 0xFFFF_FFA0), 0xFFFF_FFA0);
        // Then audio wraps on its own cursor.
        assert_eq!(u.unwrap(Track::Audio, 0x0000_0030), (1i64 << 32) + 0x30);
    }

    #[test]
    fn timestamp_unwrap_leaves_small_backward_jitter_alone() {
        // A small backward step (< 2^31) is not a wrap: no epoch is added here, and the
        // per-track monotonic clamp downstream owns jitter.
        let mut u = TsUnwrap::default();
        assert_eq!(u.unwrap(Track::Video, 10_000), 10_000);
        assert_eq!(u.unwrap(Track::Video, 9_900), 9_900);
    }

    #[test]
    fn timestamp_jumps_are_reported_once_and_pauses_are_not() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut u = TsUnwrap::default();
        assert_eq!(u.jump(Track::Video, 0, at(0)), None);
        assert_eq!(u.jump(Track::Video, 33, at(33)), None);
        // OBS sent nothing for 8 s: the clock moved, and the timestamps with it or not at all.
        assert_eq!(u.jump(Track::Video, 66, at(8_066)), None);
        assert_eq!(u.jump(Track::Video, 8_100, at(16_100)), None);
        // A minute forward in one frame. Audio is judged on its own.
        assert_eq!(u.jump(Track::Audio, 16_100, at(16_100)), None);
        assert_eq!(
            u.jump(Track::Video, 68_133, at(16_133)),
            Some(TimestampJump {
                moved_ms: 60_033,
                elapsed_ms: 33,
                unlogged: 0
            })
        );
        assert_eq!(u.jump(Track::Audio, 16_121, at(16_121)), None);
        // Steady again: nothing. Two more jumps within 10 s are counted, not logged.
        assert_eq!(u.jump(Track::Video, 68_166, at(16_166)), None);
        assert_eq!(u.jump(Track::Video, 10_000, at(16_200)), None);
        assert_eq!(u.jump(Track::Video, 20_000, at(16_233)), None);
        assert_eq!(
            u.jump(Track::Video, 15_000, at(30_000)),
            Some(TimestampJump {
                moved_ms: -5_000,
                elapsed_ms: 13_767,
                unlogged: 2
            })
        );
    }

    fn guard_shared() -> Arc<Shared> {
        let core = Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        };
        Arc::new(Shared::new(RelayEngine::new(&core)))
    }

    /// **OBS publishing with zero live destinations is `reconnecting`, not `live`.**
    ///
    /// This is the state the Health screen must treat as unmeasurable. When no destination is
    /// live the pump short-circuits at `if !live { continue; }` and never polls the engine, so
    /// its pacing counters stop advancing and whatever they last held goes stale.
    /// The panel keys its measurement-validity off exactly this `conn` value, so the mapping
    /// is a contract between the two and belongs under test here rather than only in the UI.
    #[tokio::test]
    async fn obs_publishing_with_no_live_destination_reads_reconnecting() {
        let shared = guard_shared();

        // Nothing at all yet: no publisher, no egress.
        assert_eq!(shared.snapshot().await.conn, "waiting");

        // OBS connects but nothing has ever reached a destination.
        shared
            .claim_publisher(1, &EgressPool::new(shared.clone()))
            .await;
        assert_eq!(
            shared.snapshot().await.conn,
            "connecting",
            "before the first successful publish this is `connecting`, not `reconnecting`"
        );

        // A destination comes up: the only state in which pacing is observable.
        shared.set_egress_live(true).await;
        assert_eq!(shared.snapshot().await.conn, "live");

        // Every destination drops while OBS keeps publishing. THE CASE UNDER TEST.
        shared.set_egress_live(false).await;
        let snap = shared.snapshot().await;
        assert_eq!(
            snap.conn, "reconnecting",
            "OBS still publishing with zero live egress must not read as `live`"
        );

        // And recovery returns to live, so the KPI is not permanently disabled by one drop.
        shared.set_egress_live(true).await;
        assert_eq!(shared.snapshot().await.conn, "live");
    }

    #[tokio::test]
    async fn broadcast_generation_follows_publish_order_and_repeated_sockets() {
        let shared = guard_shared();
        let pool = EgressPool::new(shared.clone());
        assert!(shared.claim_publisher(20, &pool).await);
        let first = shared.snapshot().await.broadcast_id;
        assert!(shared.release_publisher(20).await);
        // An earlier accepted TCP socket may only now finish authenticating.
        assert!(shared.claim_publisher(10, &pool).await);
        let second = shared.snapshot().await.broadcast_id;
        assert!(second > first);
        assert!(shared.release_publisher(10).await);
        assert!(shared.claim_publisher(10, &pool).await);
        assert!(shared.snapshot().await.broadcast_id > second);
    }

    #[tokio::test]
    async fn input_end_snapshot_distinguishes_unpublish_from_socket_loss() {
        let shared = guard_shared();
        let pool = EgressPool::new(shared.clone());
        assert!(shared.claim_publisher(1, &pool).await);
        shared.mark_input_clean(1).await;
        assert!(shared.release_publisher(1).await);
        let clean = shared.snapshot().await;
        assert_eq!(clean.last_input_end, Some(InputEnd::Clean));
        assert_eq!(clean.input_drop_seq, 0);
        assert!(shared.claim_publisher(2, &pool).await);
        assert!(shared.release_publisher(2).await);
        let dropped = shared.snapshot().await;
        assert_eq!(dropped.last_input_end, Some(InputEnd::Dropped));
        assert_eq!(dropped.input_drop_seq, 1);
        assert!(dropped.broadcast_id > clean.broadcast_id);
    }

    #[tokio::test]
    async fn publisher_guard_release_reports_claim_and_disarms() {
        let shared = guard_shared();
        shared
            .claim_publisher(3, &EgressPool::new(shared.clone()))
            .await;
        let g = PublisherGuard::new(shared.clone(), 3);
        assert!(
            g.release().await,
            "the guard for the claiming conn reports true"
        );
        assert!(!shared.is_obs().await, "release frees the publish claim");
        // A guard for a connection that never published is a harmless no-op.
        let g2 = PublisherGuard::new(shared.clone(), 99);
        assert!(!g2.release().await, "a non-publishing conn reports false");
    }

    #[tokio::test]
    async fn publisher_guard_releases_on_drop_without_release() {
        // Simulates `handle_ingest` panicking between claim and the normal release: the
        // guard is dropped while still armed and must free the claim on its own, or egress
        // stays pinned "live" forever.
        let shared = guard_shared();
        shared
            .claim_publisher(7, &EgressPool::new(shared.clone()))
            .await;
        assert!(shared.is_obs().await, "precondition: OBS claimed");
        {
            let _g = PublisherGuard::new(shared.clone(), 7);
            // dropped here WITHOUT calling release()
        }
        // Drop hands the release to a detached task; wait for it to land.
        let mut freed = false;
        for _ in 0..200 {
            if !shared.is_obs().await {
                freed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            freed,
            "an armed guard's Drop must release the publish claim"
        );
    }

    #[tokio::test]
    async fn publisher_guard_drop_leaves_a_newer_publisher_alone() {
        // The stale conn's Drop must not evict a publisher that reclaimed in the meantime:
        // release is keyed on `conn`, so dropping conn 7's guard after conn 8 took over is
        // a no-op.
        let shared = guard_shared();
        shared
            .claim_publisher(7, &EgressPool::new(shared.clone()))
            .await;
        {
            let _g = PublisherGuard::new(shared.clone(), 7);
            shared.release_publisher(7).await;
            shared
                .claim_publisher(8, &EgressPool::new(shared.clone()))
                .await;
        }
        // Give any detached drop-release a chance to (wrongly) fire.
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            shared.is_obs().await,
            "conn 7's guard must not release conn 8's live claim"
        );
    }

    #[test]
    fn ingest_binds_loopback_only() {
        // Security: the ingest must never be reachable off-box.
        assert!(
            INGEST_BIND_IP.is_loopback(),
            "ingest must bind loopback, got {INGEST_BIND_IP}"
        );
        assert!(
            !INGEST_BIND_IP.is_unspecified(),
            "ingest must never bind 0.0.0.0"
        );
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(parse_rtmp_url("http://x/y/z").is_err());
        assert!(parse_rtmp_url("rtmp://host/app").is_err());
        assert!(parse_rtmp_url("rtmp://host").is_err());
        // Same shape rules apply to the TLS scheme; and a scheme that merely *starts* like
        // ours is still not ours.
        assert!(parse_rtmp_url("rtmps://host/app").is_err());
        assert!(parse_rtmp_url("rtmps://host").is_err());
        assert!(parse_rtmp_url("rtmpss://host/app/k").is_err());
        assert!(parse_rtmp_url("rtmpe://host/app/k").is_err());
    }

    /// Bind an ingest server on an ephemeral loopback port, returning its shared engine
    /// and address. This drives the *production* accept loop (`spawn_ingest`), so tests
    /// see the real per-connection lifecycle - including concurrent connections.
    async fn spawn_test_ingest(token: &str) -> (Arc<Shared>, std::net::SocketAddr) {
        spawn_test_ingest_limited(token, IngestLimits::default()).await
    }

    /// Like [`spawn_test_ingest`], but with injectable [`IngestLimits`] so the timeout /
    /// connection-cap paths can be exercised quickly and deterministically.
    async fn spawn_test_ingest_limited(
        token: &str,
        limits: IngestLimits,
    ) -> (Arc<Shared>, std::net::SocketAddr) {
        let core = Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        };
        let shared = Arc::new(Shared::new(RelayEngine::new(&core)));

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        spawn_ingest(
            listener,
            shared.clone(),
            EgressPool::new(shared.clone()),
            Arc::new(token.to_string()),
            limits,
        );
        (shared, addr)
    }

    /// Act as a mini-OBS: handshake, connect, and publish with `token`. Returns the socket
    /// and client session once the server has accepted the publish.
    async fn mini_obs_publish(
        addr: std::net::SocketAddr,
        token: &str,
    ) -> (TcpStream, ClientSession) {
        let mut stream = TcpStream::connect(addr).await.unwrap();

        // Client handshake.
        let mut hs = Handshake::new(PeerType::Client);
        write_bytes(&mut stream, &hs.generate_outbound_p0_and_p1().unwrap())
            .await
            .unwrap();
        let mut buf = [0u8; 8192];
        let leftover = loop {
            let n = stream.read(&mut buf).await.unwrap();
            match hs.process_bytes(&buf[..n]).unwrap() {
                HandshakeProcessResult::InProgress { response_bytes } => {
                    write_bytes(&mut stream, &response_bytes).await.unwrap();
                }
                HandshakeProcessResult::Completed {
                    response_bytes,
                    remaining_bytes,
                } => {
                    write_bytes(&mut stream, &response_bytes).await.unwrap();
                    break remaining_bytes;
                }
            }
        };

        let (mut cs, initial) = ClientSession::new(ClientSessionConfig::new()).unwrap();
        write_client_results(&mut stream, initial).await.unwrap();
        write_client_results(
            &mut stream,
            vec![cs.request_connection("live".into()).unwrap()],
        )
        .await
        .unwrap();
        if !leftover.is_empty() {
            let r = cs.handle_input(&leftover).unwrap();
            write_client_results(&mut stream, r).await.unwrap();
        }

        loop {
            let n = match tokio::time::timeout(Duration::from_millis(250), stream.read(&mut buf))
                .await
            {
                Ok(Ok(n)) if n > 0 => n,
                _ => continue,
            };
            let mut accepted = false;
            for r in cs.handle_input(&buf[..n]).unwrap() {
                match r {
                    ClientSessionResult::OutboundResponse(p) => {
                        write_bytes(&mut stream, &p.bytes).await.unwrap()
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::ConnectionRequestAccepted,
                    ) => {
                        write_client_results(
                            &mut stream,
                            vec![cs
                                .request_publishing(token.into(), PublishRequestType::Live)
                                .unwrap()],
                        )
                        .await
                        .unwrap();
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::PublishRequestAccepted,
                    ) => {
                        accepted = true;
                    }
                    _ => {}
                }
            }
            if accepted {
                return (stream, cs);
            }
        }
    }

    /// Act as a mini-OBS that publishes with a (deliberately wrong) `token` and expects the
    /// server to REJECT. Production discards the `_error` packet and drops the connection
    /// right after `reject_request` (see `handle_ingest_event`), so a rejection is observed
    /// as the socket reaching EOF (or erroring) *without* ever raising
    /// `PublishRequestAccepted`. Returns `Ok(())` once the rejection is observed, or `Err`
    /// if the server unexpectedly accepts the bad-token publish.
    async fn mini_obs_publish_expect_reject(
        addr: std::net::SocketAddr,
        token: &str,
    ) -> Result<bool> {
        let mut stream = TcpStream::connect(addr).await?;

        // Client handshake (identical to `mini_obs_publish`).
        let mut hs = Handshake::new(PeerType::Client);
        write_bytes(&mut stream, &hs.generate_outbound_p0_and_p1().unwrap()).await?;
        let mut buf = [0u8; 8192];
        let leftover = loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                bail!("server closed the connection during the handshake");
            }
            match hs.process_bytes(&buf[..n]).unwrap() {
                HandshakeProcessResult::InProgress { response_bytes } => {
                    write_bytes(&mut stream, &response_bytes).await?;
                }
                HandshakeProcessResult::Completed {
                    response_bytes,
                    remaining_bytes,
                } => {
                    write_bytes(&mut stream, &response_bytes).await?;
                    break remaining_bytes;
                }
            }
        };

        let (mut cs, initial) = ClientSession::new(ClientSessionConfig::new()).unwrap();
        write_client_results(&mut stream, initial).await?;
        write_client_results(
            &mut stream,
            vec![cs.request_connection("live".into()).unwrap()],
        )
        .await?;
        if !leftover.is_empty() {
            let r = cs.handle_input(&leftover).unwrap();
            write_client_results(&mut stream, r).await?;
        }

        loop {
            // A plain read: the outer `tokio::time::timeout` at the call site bounds the
            // whole flow, and a server that neither accepts nor drops is itself a bug we
            // want the test to catch (as a timeout), not to paper over.
            let n = match stream.read(&mut buf).await {
                Ok(0) => return Ok(false), // legacy bad-token rejection closes the socket
                Ok(n) => n,
                Err(_) => return Ok(false), // connection reset = rejected
            };
            for r in cs.handle_input(&buf[..n]).unwrap() {
                match r {
                    ClientSessionResult::OutboundResponse(p) => {
                        // The socket may already be closing behind the reject; a failed
                        // write is another rejection signal, not a test failure.
                        if write_bytes(&mut stream, &p.bytes).await.is_err() {
                            return Ok(false);
                        }
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::ConnectionRequestAccepted,
                    ) => {
                        write_client_results(
                            &mut stream,
                            vec![cs
                                .request_publishing(token.into(), PublishRequestType::Live)
                                .unwrap()],
                        )
                        .await?;
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::PublishRequestAccepted,
                    ) => {
                        bail!("server accepted a publish with the wrong token");
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::UnhandleableOnStatusCode { code },
                    ) if code == "NetStream.Publish.Denied"
                        || code == "NetStream.Publish.BadName" =>
                    {
                        return Ok(true)
                    }
                    ClientSessionResult::RaisedEvent(
                        ClientSessionEvent::UnknownTransactionResultReceived {
                            additional_values,
                            ..
                        },
                    ) => {
                        if additional_values
                            .into_iter()
                            .filter_map(|value| value.get_object_properties())
                            .any(|mut fields| {
                                fields
                                    .remove("code")
                                    .and_then(|value| value.get_string())
                                    .as_deref()
                                    == Some("NetStream.Publish.Denied")
                            })
                        {
                            return Ok(true);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// End-to-end ingest: an rml_rtmp client (a mini-OBS) handshakes, connects,
    /// authenticates with the publish token, and publishes a keyframe - and the shared
    /// engine must buffer it. Proves the whole OBS-facing path incl. token auth.
    #[tokio::test]
    async fn ingest_accepts_authorized_publish_and_feeds_engine() {
        let (shared, addr) = spawn_test_ingest("tok-123").await;
        let s2 = shared.clone();

        let result = tokio::time::timeout(Duration::from_secs(5), async move {
            let (mut stream, mut cs) = mini_obs_publish(addr, "tok-123").await;
            // A valid AVC IDR NALU tag body.
            let body = Bytes::from(vec![0x17u8, 0x01, 0, 0, 0, 0xDE, 0xAD]);
            write_client_results(
                &mut stream,
                vec![cs
                    .publish_video_data(body, RtmpTimestamp::new(0), false)
                    .unwrap()],
            )
            .await
            .unwrap();
            loop {
                if s2.engine.lock().await.stats().buffered_bytes > 0 {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("ingest publish flow timed out");

        assert!(result, "engine should have buffered the published keyframe");
        assert!(shared.engine.lock().await.stats().buffered_bytes > 0);
    }

    /// A new accepted publisher cannot inherit the previous broadcast's media state.
    #[tokio::test]
    async fn new_publisher_cannot_replay_the_previous_broadcast() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let destination = test_target("sink", listener.local_addr().unwrap());
            let sink = spawn_capturing_sink(listener, false, true);
            let shared = Arc::new(Shared::new(RelayEngine::new(&Config {
                default_delay_secs: 30,
                max_delay_secs: 60,
                ..Config::default()
            })));
            let (pool, pump) = spawn_test_egress(&shared, vec![destination]).await;
            let input = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let addr = input.local_addr().unwrap();
            let ingest = spawn_ingest(
                input,
                shared.clone(),
                pool.clone(),
                Arc::new("epoch".into()),
                IngestLimits::default(),
            );

            let (mut a, mut client_a) = mini_obs_publish(addr, "epoch").await;
            send_sentinel_broadcast(&mut a, &mut client_a, 300_000, b'A').await;
            assert!(wait_until(5, || sink.video_tags.load(Ordering::SeqCst) >= 4).await);
            assert_eq!(
                shared
                    .metadata
                    .lock()
                    .await
                    .as_ref()
                    .unwrap()
                    .encoder
                    .as_deref(),
                Some("fixture-A")
            );
            let old_id = shared.snapshot().await.broadcast_id;
            // A destination-only reconnect preserves this input's buffered history.
            {
                let mut engine = shared.engine.lock().await;
                let buffered = engine.stats().buffered_bytes;
                engine.on_reconnect();
                assert_eq!(engine.stats().buffered_bytes, buffered);
            }
            drop(a);
            while shared.is_obs().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // A publish during the drain would continue this broadcast; ending it first
            // makes the next publish a new one.
            assert!(
                shared.is_draining().await,
                "the delayed tail should still be airing"
            );
            shared.end_now().await;
            assert!(!shared.is_active().await);
            let (mut b, mut client_b) = mini_obs_publish(addr, "epoch").await;
            let fresh = shared.snapshot().await;
            assert_ne!(fresh.broadcast_id, old_id);
            assert_eq!(fresh.buffered_bytes, 0);
            assert_eq!(fresh.forced_cuts, 0);
            assert_eq!(fresh.target_ms, 30_000);
            assert_eq!(pool.session_losses().await.dropped, 0);
            assert!(shared.metadata.lock().await.is_none());
            send_sentinel_broadcast(&mut b, &mut client_b, 0, b'B').await;
            assert!(
                wait_until(6, || sink
                    .packets
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, track, _, data)| *track == Track::Video
                        && data.get(1) == Some(&1)
                        && data.last() == Some(&b'B'))
                    .count()
                    >= 3)
                .await
            );
            {
                let packets = sink.packets.lock().unwrap();
                let port_b = packets
                    .iter()
                    .find(|(_, _, _, data)| data.last() == Some(&b'B'))
                    .unwrap()
                    .0;
                let mut last = [None, None];
                let mut headers = [false, false];
                for (_, track, timestamp, data) in packets.iter().filter(|p| p.0 == port_b) {
                    assert_eq!(
                        data.last(),
                        Some(&b'B'),
                        "old media/header crossed input generation"
                    );
                    let index = if *track == Track::Video { 0 } else { 1 };
                    if data.get(1) == Some(&0) {
                        headers[index] = true;
                        continue;
                    }
                    if let Some(prev) = last[index] {
                        assert!(*timestamp > prev);
                    }
                    last[index] = Some(*timestamp);
                }
                assert!(headers.into_iter().all(|seen| seen));
                assert!(last.into_iter().all(|value| value.is_some()));
            }
            drop(b);
            ingest.shutdown().await;
            pump.abort();
            pool.shutdown().await;
        })
        .await
        .unwrap();
    }

    /// A real-time mini-OBS publish: codec headers tagged `marker`, then one video frame
    /// (a keyframe every second) and one audio frame every 100 ms for `frames` frames.
    /// Every media payload ends with its sequence number and `marker`, and `sent`
    /// records when each one left, so a test can measure the delay viewers actually get.
    async fn publish_realtime(
        stream: &mut TcpStream,
        client: &mut ClientSession,
        frames: u32,
        marker: u8,
        sent: &mut Vec<(u8, u32, Instant)>,
    ) {
        publish_realtime_with_pause(stream, client, frames, marker, sent, None).await;
    }

    async fn publish_realtime_with_pause(
        stream: &mut TcpStream,
        client: &mut ClientSession,
        frames: u32,
        marker: u8,
        sent: &mut Vec<(u8, u32, Instant)>,
        pause: Option<(u32, Duration)>,
    ) {
        let headers = vec![
            client
                .publish_video_data(
                    Bytes::from(vec![0x17, 0, 0, 0, 0, marker]),
                    RtmpTimestamp::new(0),
                    false,
                )
                .unwrap(),
            client
                .publish_audio_data(
                    Bytes::from(vec![0xAF, 0, 0x11, 0x90, marker]),
                    RtmpTimestamp::new(0),
                    false,
                )
                .unwrap(),
        ];
        write_client_results(stream, headers).await.unwrap();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut source_start = None;
        for seq in 0..frames {
            tick.tick().await;
            if let Some((at, duration)) = pause {
                if seq == at {
                    tokio::time::sleep(duration).await;
                }
            }
            // Encode the sender's actual clock, rather than an ideal schedule. A busy
            // runner can pause this task; fixed seq*100 DTS would then make correctly
            // source-paced egress appear to send those late packets too early.
            let sent_now = Instant::now();
            let start = source_start.get_or_insert(sent_now);
            let timestamp = RtmpTimestamp::new(
                u32::try_from(sent_now.duration_since(*start).as_millis()).unwrap(),
            );
            let mut video = vec![if seq % 10 == 0 { 0x17 } else { 0x27 }, 1, 0, 0, 0];
            video.extend_from_slice(&seq.to_le_bytes());
            video.push(marker);
            let mut audio = vec![0xAF, 1];
            audio.extend_from_slice(&seq.to_le_bytes());
            audio.push(marker);
            sent.push((marker, seq, sent_now));
            write_client_results(
                stream,
                vec![
                    client
                        .publish_video_data(Bytes::from(video), timestamp, false)
                        .unwrap(),
                    client
                        .publish_audio_data(Bytes::from(audio), timestamp, false)
                        .unwrap(),
                ],
            )
            .await
            .unwrap();
        }
    }

    /// The (marker, sequence number) a `publish_realtime` media payload carries.
    fn realtime_id(data: &[u8]) -> Option<(u8, u32)> {
        if data.get(1) != Some(&1) || data.len() < 6 {
            return None;
        }
        let marker = *data.last()?;
        let seq = data.get(data.len() - 5..data.len() - 1)?;
        Some((marker, u32::from_le_bytes(seq.try_into().ok()?)))
    }

    type DelayedRelay = (
        Arc<Shared>,
        Arc<EgressPool>,
        tokio::task::JoinHandle<()>,
        IngestTask,
        Arc<SinkState>,
        std::net::SocketAddr,
    );

    /// A relay with `delay_secs` of delay, one capturing destination and a real ingest.
    async fn spawn_delayed_relay(delay_secs: u32) -> DelayedRelay {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let destination = test_target("sink", listener.local_addr().unwrap());
        let sink = spawn_capturing_sink(listener, false, true);
        let shared = Arc::new(Shared::new(RelayEngine::new(&Config {
            default_delay_secs: delay_secs,
            max_delay_secs: 60,
            ..Config::default()
        })));
        let (pool, pump) = spawn_test_egress(&shared, vec![destination]).await;
        let input = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = input.local_addr().unwrap();
        let ingest = spawn_ingest(
            input,
            shared.clone(),
            pool.clone(),
            Arc::new("delay".into()),
            IngestLimits::default(),
        );
        (shared, pool, pump, ingest, sink, addr)
    }

    /// The v0.1.4 report: a stream started with a 30 s delay went out live. Measured on the
    /// wall clock through the real ingest, pump and destination writer: nothing reaches the
    /// destination before the delay has passed, every packet airs at least the delay after
    /// OBS sent it, nothing is replayed, and when OBS stops the delayed tail still airs
    /// before the destination's publish ends.
    #[tokio::test]
    async fn a_delayed_broadcast_airs_every_packet_late_once_and_keeps_its_tail() {
        const DELAY_MS: u128 = 7_000;
        tokio::time::timeout(Duration::from_secs(40), async {
            let (shared, pool, pump, ingest, sink, addr) = spawn_delayed_relay(7).await;
            let (mut obs, mut client) = mini_obs_publish(addr, "delay").await;
            let mut sent = Vec::new();
            let observer = async {
                tokio::time::sleep(Duration::from_millis(1_000)).await;
                // Seven seconds out, the destination is not even connected yet: no idle
                // publish is held open for the whole delay.
                (
                    shared.snapshot().await,
                    sink.connects.load(Ordering::SeqCst),
                )
            };
            let ((), (early, connects_early)) = tokio::join!(
                publish_realtime_with_pause(
                    &mut obs,
                    &mut client,
                    90,
                    b'A',
                    &mut sent,
                    Some((32, Duration::from_millis(250))),
                ),
                observer
            );
            assert_eq!(early.conn, "starting");
            assert!(!early.output_started);
            assert_eq!(
                early.delay_ms, 0,
                "viewers see nothing yet, so no delay is shown"
            );
            assert!(early.starting_in_ms > 5_000, "{}", early.starting_in_ms);
            assert_eq!(connects_early, 0);
            let on_air = shared.snapshot().await;
            assert_eq!(on_air.conn, "live");
            assert!(on_air.output_started);
            assert!(
                (6_500..=8_000).contains(&on_air.delay_ms),
                "shown delay {}",
                on_air.delay_ms
            );

            drop((obs, client));
            while shared.is_obs().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let ending = shared.snapshot().await;
            assert_eq!(ending.conn, "ending");
            assert!(ending.broadcasting);
            assert!(ending.ending_in_ms > 5_000, "{}", ending.ending_in_ms);
            assert!(wait_until(15, || sink.finished.load(Ordering::SeqCst)).await);
            assert!(!shared.is_active().await);

            let sent_at: HashMap<(u8, u32), Instant> =
                sent.iter().map(|(m, s, t)| ((*m, *s), *t)).collect();
            let packets = sink.packets.lock().unwrap().clone();
            let arrived = sink.arrived.lock().unwrap().clone();
            let finished_at = sink.finished_at.lock().unwrap().unwrap();
            let mut last = [None::<u32>, None::<u32>];
            let mut video_seqs = Vec::new();
            for ((_, track, _, data), at) in packets.iter().zip(arrived.iter()) {
                let Some(id) = realtime_id(data) else {
                    continue;
                };
                let lag = at.duration_since(sent_at[&id]).as_millis();
                assert!(
                    lag + 50 >= DELAY_MS,
                    "{id:?} aired {lag} ms after OBS sent it"
                );
                let index = usize::from(*track == Track::Audio);
                assert!(
                    last[index].is_none_or(|prev| id.1 > prev),
                    "{id:?} replayed or reordered after {:?}",
                    last[index]
                );
                last[index] = Some(id.1);
                if *track == Track::Video {
                    video_seqs.push(id.1);
                }
                assert!(*at <= finished_at, "media after the publish ended");
            }
            // Output starts on the first keyframe and nothing after it is lost.
            assert_eq!(
                video_seqs,
                (0..90).collect::<Vec<_>>(),
                "frames lost or the tail cut"
            );
            ingest.shutdown().await;
            pump.abort();
            pool.shutdown().await;
        })
        .await
        .unwrap();
    }

    /// Raising the delay before output starts pushes the start back: a destination that
    /// already connected for the earlier start must not sit on an idle publish for the whole
    /// new wait (services may drop a publish that carries no media).
    #[tokio::test]
    async fn raising_the_delay_before_the_start_releases_the_destination() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let (shared, pool, pump, ingest, sink, addr) = spawn_delayed_relay(4).await;
            let (mut obs, mut client) = mini_obs_publish(addr, "delay").await;
            let mut sent = Vec::new();
            let raise = async {
                assert!(wait_until(5, || sink.connects.load(Ordering::SeqCst) > 0).await);
                {
                    let mut engine = shared.engine.lock().await;
                    engine.set_delay_ms(40_000);
                    shared.rearm(&engine);
                }
                assert!(wait_until(3, || sink.finished.load(Ordering::SeqCst)).await);
            };
            tokio::join!(
                publish_realtime(&mut obs, &mut client, 60, b'A', &mut sent),
                raise
            );
            let snap = shared.snapshot().await;
            assert_eq!(snap.conn, "starting");
            assert!(!snap.output_started);
            assert!(
                sink.video_tags.load(Ordering::SeqCst) == 0,
                "media aired early"
            );
            ingest.shutdown().await;
            pump.abort();
            pool.shutdown().await;
        })
        .await
        .unwrap();
    }

    /// OBS reconnects while the previous publish's delayed tail is still airing (an encoder
    /// restart, a network blip). The broadcast continues: the old tail airs in full, then
    /// the new publish under its own codec headers at the same delay, with every track's
    /// timestamps still moving forward on the one destination connection.
    #[tokio::test]
    async fn obs_reconnecting_during_the_drain_continues_the_broadcast() {
        const DELAY_MS: u128 = 3_000;
        tokio::time::timeout(Duration::from_secs(40), async {
            let (shared, pool, pump, ingest, sink, addr) = spawn_delayed_relay(3).await;
            let mut sent = Vec::new();
            let (mut a, mut client_a) = mini_obs_publish(addr, "delay").await;
            publish_realtime(&mut a, &mut client_a, 50, b'A', &mut sent).await;
            let first_id = shared.snapshot().await.broadcast_id;
            drop((a, client_a));
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(shared.snapshot().await.conn, "ending");
            let (mut b, mut client_b) = mini_obs_publish(addr, "delay").await;
            assert_eq!(
                shared.snapshot().await.broadcast_id,
                first_id,
                "a new broadcast began"
            );
            publish_realtime(&mut b, &mut client_b, 30, b'B', &mut sent).await;
            drop((b, client_b));
            assert!(wait_until(15, || sink.finished.load(Ordering::SeqCst)).await);

            let sent_at: HashMap<(u8, u32), Instant> =
                sent.iter().map(|(m, s, t)| ((*m, *s), *t)).collect();
            let packets = sink.packets.lock().unwrap().clone();
            let arrived = sink.arrived.lock().unwrap().clone();
            let port = packets[0].0;
            assert!(
                packets.iter().all(|p| p.0 == port),
                "the destination reconnected"
            );
            let mut wire = [None::<u32>, None::<u32>];
            let mut order = Vec::new();
            let mut header_b = [false, false];
            for ((_, track, timestamp, data), at) in packets.iter().zip(arrived.iter()) {
                let index = usize::from(*track == Track::Audio);
                if let Some(prev) = wire[index] {
                    assert!(*timestamp >= prev, "{track:?} wire time went backwards");
                }
                wire[index] = Some(*timestamp);
                if data.get(1) == Some(&0) {
                    if data.last() == Some(&b'B') {
                        header_b[index] = true;
                    }
                    continue;
                }
                let Some(id) = realtime_id(data) else {
                    continue;
                };
                if id.0 == b'B' {
                    assert!(header_b[index], "B media before B's {track:?} header");
                }
                let lag = at.duration_since(sent_at[&id]).as_millis();
                assert!(
                    lag + 50 >= DELAY_MS,
                    "{id:?} aired {lag} ms after OBS sent it"
                );
                if *track == Track::Video {
                    order.push(id);
                }
            }
            let expected: Vec<(u8, u32)> = (0..50)
                .map(|s| (b'A', s))
                .chain((0..30).map(|s| (b'B', s)))
                .collect();
            assert_eq!(
                order, expected,
                "the old tail or the new publish lost frames"
            );
            ingest.shutdown().await;
            pump.abort();
            pool.shutdown().await;
        })
        .await
        .unwrap();
    }

    async fn send_sentinel_broadcast(
        stream: &mut TcpStream,
        client: &mut ClientSession,
        base: u32,
        marker: u8,
    ) {
        let mut metadata = StreamMetadata::new();
        metadata.encoder = Some(format!("fixture-{}", char::from(marker)));
        let mut packets = vec![
            client.publish_metadata(&metadata).unwrap(),
            client
                .publish_video_data(
                    Bytes::from(vec![0x17, 0, 0, 0, 0, marker]),
                    RtmpTimestamp::new(base),
                    false,
                )
                .unwrap(),
            client
                .publish_audio_data(
                    Bytes::from(vec![0xAF, 0, 0x11, 0x90, marker]),
                    RtmpTimestamp::new(base),
                    false,
                )
                .unwrap(),
        ];
        for second in 0..40 {
            let timestamp = RtmpTimestamp::new(base + second * 1000);
            packets.push(
                client
                    .publish_video_data(
                        Bytes::from(vec![
                            if second % 2 == 0 { 0x17 } else { 0x27 },
                            1,
                            0,
                            0,
                            0,
                            marker,
                        ]),
                        timestamp,
                        false,
                    )
                    .unwrap(),
            );
            packets.push(
                client
                    .publish_audio_data(Bytes::from(vec![0xAF, 1, marker]), timestamp, false)
                    .unwrap(),
            );
        }
        write_client_results(stream, packets).await.unwrap();
    }

    #[tokio::test]
    async fn a_second_authenticated_publisher_is_rejected_until_the_owner_ends() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let (shared, addr) = spawn_test_ingest("exclusive").await;
            let (mut owner, mut client) = mini_obs_publish(addr, "exclusive").await;
            send_sentinel_broadcast(&mut owner, &mut client, 100_000, b'A').await;
            while shared.engine.lock().await.stats().buffered_bytes == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let before = shared.snapshot().await;
            mini_obs_publish_expect_reject(addr, "exclusive")
                .await
                .unwrap();
            let after = shared.snapshot().await;
            assert_eq!(after.broadcast_id, before.broadcast_id);
            assert!(after.broadcasting);
            assert!(after.error.is_none());
            assert!(after.buffered_bytes >= before.buffered_bytes);
            drop(owner);
            while shared.is_obs().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                shared.is_draining().await,
                "the recorded opening belongs to this broadcast until ended"
            );
            shared.end_now().await;
            let (_next, _) = mini_obs_publish(addr, "exclusive").await;
            assert_ne!(shared.snapshot().await.broadcast_id, before.broadcast_id);
            assert_eq!(shared.snapshot().await.buffered_bytes, 0);
        })
        .await
        .unwrap();
    }

    /// A connection that never owned the publisher must not tear down its broadcast.
    #[tokio::test]
    async fn a_stray_ingest_connection_cannot_end_a_live_publish() {
        let (shared, addr) = spawn_test_ingest("tok-live").await;

        // `_stream` must stay bound: dropping it would close the publishing socket.
        let (_stream, _cs) =
            tokio::time::timeout(Duration::from_secs(5), mini_obs_publish(addr, "tok-live"))
                .await
                .expect("publish timed out");
        assert!(shared.is_obs().await, "the publish should be live");

        // A non-RTMP probe: connect, send garbage, disconnect. Exactly what a browser
        // hitting http://127.0.0.1:1935/ or a port scanner does.
        {
            let mut probe = TcpStream::connect(addr).await.unwrap();
            probe.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
            probe.shutdown().await.unwrap();
        }
        // A second stray: an RTMP client that connects but fails token auth.
        {
            let mut bad = TcpStream::connect(addr).await.unwrap();
            bad.write_all(b"\x03bogus-handshake").await.unwrap();
            bad.shutdown().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert!(
            shared.is_obs().await,
            "a stray connection must not end the live publish"
        );
        let snap = shared.snapshot().await;
        assert!(
            snap.error.is_none(),
            "a stray connection must not raise a UI error, got {:?}",
            snap.error
        );
        assert_ne!(snap.conn, "waiting", "the UI must still show OBS connected");
    }

    /// Relay restart regression: accepted ingest handlers used to be detached from
    /// `RelayHandle`, so shutdown closed the listener but left the active OBS socket feeding the
    /// old Shared. OBS therefore stayed attached to a dead generation while a new listener on the
    /// same port waited forever. Explicit shutdown must close that socket and join the handler.
    #[tokio::test]
    async fn relay_shutdown_closes_active_obs_and_restart_accepts_a_new_publisher() {
        // Reserve an ephemeral port only long enough to learn its number. RelayHandle owns the
        // production bind path; the tiny release-to-bind window is acceptable inside one process.
        let reservation = TcpListener::bind((INGEST_BIND_IP, 0)).await.unwrap();
        let addr = reservation.local_addr().unwrap();
        drop(reservation);

        let config = || RelayConfig {
            vertical_publish_token: None,
            relay_port: addr.port(),
            publish_token: "restart-token".to_string(),
            targets: Vec::new(),
            core: Config {
                relay_port: addr.port(),
                default_delay_secs: 0,
                max_delay_secs: 60,
                ..Config::default()
            },
        };

        let old = RelayHandle::start(config()).await.unwrap();
        let (mut old_obs, _old_session) = tokio::time::timeout(
            Duration::from_secs(5),
            mini_obs_publish(addr, "restart-token"),
        )
        .await
        .expect("first publish timed out");
        assert!(old.shared.is_obs().await, "the first relay should own OBS");
        let mut idle_probe = TcpStream::connect(addr)
            .await
            .expect("a second accepted connection should open");
        tokio::time::sleep(Duration::from_millis(20)).await;

        tokio::time::timeout(Duration::from_secs(5), old.shutdown())
            .await
            .expect("relay shutdown hung with an active publisher");
        assert!(
            !old.shared.is_obs().await,
            "shutdown must release the old publisher before returning"
        );

        // There can be a final RTMP control frame buffered in the socket. Drain until EOF/reset;
        // either is a definitive close on Windows and Unix, while a timeout proves the zombie.
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut byte = [0u8; 1];
            loop {
                match old_obs.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await
        .expect("the active OBS socket survived RelayHandle::shutdown");
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut byte = [0u8; 1];
            loop {
                match idle_probe.read(&mut byte).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await
        .expect("a non-publishing accepted socket survived RelayHandle::shutdown");

        let replacement = RelayHandle::start(config())
            .await
            .expect("the replacement relay must bind the same port");
        let (_new_obs, _new_session) = tokio::time::timeout(
            Duration::from_secs(5),
            mini_obs_publish(addr, "restart-token"),
        )
        .await
        .expect("replacement publish timed out");
        assert!(
            replacement.shared.is_obs().await,
            "the replacement relay should accept OBS immediately"
        );
        assert!(
            !old.shared.is_obs().await,
            "a new publisher must never mutate the retired relay generation"
        );
        replacement.shutdown().await;
    }

    /// The token is pasted by hand into another program's "Stream Key" box, so it arrives
    /// carrying whatever that journey added. A key that is character-for-character correct
    /// must not be refused because a text selection took a trailing newline with it, or
    /// because the user appended `?bandwidthtest=true` out of Twitch habit.
    #[test]
    fn a_pasted_stream_key_is_accepted_despite_whitespace_and_query_strings() {
        for raw in [
            "ss-abc123",
            "ss-abc123 ",
            " ss-abc123",
            "\tss-abc123\r\n",
            "ss-abc123?bandwidthtest=true",
            "ss-abc123?foo=bar&baz=1",
            "ss-abc123 ?bandwidthtest=true",
        ] {
            assert!(
                ct_eq(normalize_stream_key(raw), "ss-abc123"),
                "a correct key must survive being pasted: {raw:?}"
            );
        }
    }

    /// ...and normalising must not turn a genuinely wrong key into an accepted one. This is
    /// the half that matters: the token is the only thing stopping another local process
    /// from hijacking egress with the user's service keys.
    #[test]
    fn normalising_a_stream_key_never_admits_a_wrong_one() {
        for raw in [
            "ss-abc124",       // one character out
            "ss-abc12",        // truncated
            "ss-abc123x",      // extended
            "ss abc123",       // interior whitespace is not stripped
            "?ss-abc123",      // the token is not hiding in the query string
            "",                // empty
            "   ",             // whitespace only
            "SS-ABC123",       // case matters
            "ss-abc123/extra", // a path segment is not a query string
        ] {
            assert!(
                !ct_eq(normalize_stream_key(raw), "ss-abc123"),
                "a wrong key must stay rejected after normalising: {raw:?}"
            );
        }
    }

    /// Ingest-token regression. The publish token is the *only* thing stopping another
    /// local process from hijacking egress with the user's keys. A full-protocol client that
    /// completes the handshake and connect but presents the WRONG stream name must be
    /// rejected at the publish step: never claimed as the publisher, never allowed to feed
    /// the engine, and surfaced to the operator (there is no publisher to protect, so the
    /// UI error is safe to raise).
    #[tokio::test]
    async fn ingest_rejects_a_wrong_publish_token_and_never_feeds_the_engine() {
        let (shared, addr) = spawn_test_ingest("tok-good").await;

        tokio::time::timeout(
            Duration::from_secs(5),
            mini_obs_publish_expect_reject(addr, "tok-WRONG"),
        )
        .await
        .expect("the reject flow timed out (server neither accepted nor dropped)")
        .expect("the server must reject a publish with the wrong token");

        assert!(
            !shared.is_obs().await,
            "a rejected publish must never become the active publisher"
        );
        assert_eq!(
            shared.engine.lock().await.stats().buffered_bytes,
            0,
            "a rejected publish must never feed a single byte into the ring"
        );
        // `set_error` runs inside the reject branch *before* the connection is dropped, so it
        // has already happened by the time the client observes EOF above - but poll briefly
        // to stay robust against task scheduling.
        let mut err = None;
        for _ in 0..50 {
            if let Some(e) = shared.snapshot().await.error {
                err = Some(e);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let err = err.expect("the operator must be told about the wrong publish token");
        // Name the field and the two distinct key locations so users can repair the
        // rejected publish without exposing either value.
        assert!(
            err.contains("Stream Key"),
            "the wrong-token error must name the Stream Key, got: {err}"
        );
        assert!(
            err.contains("Connect OBS"),
            "the wrong-token error must say where to copy the right one from, got: {err}"
        );
        assert!(
            err.contains("landscape") && err.contains("vertical") && err.contains("Aitum Vertical"),
            "the error must distinguish the two input keys: {err}"
        );
    }

    /// While a legitimate publisher is live, another local process
    /// that drives a full RTMP publish with the WRONG token must be rejected *silently*: the
    /// live publisher stays the publisher, and - critically - the UI error state is NOT
    /// raised (raising it would freeze the delay controls mid-broadcast). This exercises the
    /// `if !is_active()` guard's false branch, which the garbage-probe stray test cannot reach
    /// (that one never completes a handshake, so it never hits the token check at all).
    #[tokio::test]
    async fn a_wrong_token_publish_cannot_disturb_a_live_publisher() {
        let (shared, addr) = spawn_test_ingest("tok-live").await;

        // The real publisher. `_stream` must stay bound - dropping it closes the publish.
        let (_stream, _cs) =
            tokio::time::timeout(Duration::from_secs(5), mini_obs_publish(addr, "tok-live"))
                .await
                .expect("the legitimate publish timed out");
        assert!(shared.is_obs().await, "the publish should be live");

        // A second local process tries to publish with the wrong token, full protocol.
        tokio::time::timeout(
            Duration::from_secs(5),
            mini_obs_publish_expect_reject(addr, "tok-WRONG"),
        )
        .await
        .expect("the reject flow timed out")
        .expect("the wrong-token intruder must be rejected");

        // Let the intruder's connection-teardown path run to completion.
        tokio::time::sleep(Duration::from_millis(150)).await;

        assert!(
            shared.is_obs().await,
            "the live publisher must remain the publisher after an intruder is rejected"
        );
        let snap = shared.snapshot().await;
        assert!(
            snap.error.is_none(),
            "a rejected intruder must not raise a UI error while OBS is live, got {:?}",
            snap.error
        );

        // Model OBS having stopped with buffered media still airing. The first socket
        // stays open so a second full publish can exercise the same token guard.
        {
            let mut state = shared.state.lock().await;
            state.publisher = None;
            state.draining = true;
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            mini_obs_publish_expect_reject(addr, "tok-WRONG"),
        )
        .await
        .expect("the wrong-token drain probe timed out")
        .expect("the wrong-token drain probe must be rejected");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let draining = shared.snapshot().await;
        assert_eq!(
            draining.conn, "ending",
            "a stray publish must not hide the drain"
        );
        assert!(
            draining.error.is_none(),
            "a stray publish raised an error during drain"
        );
    }

    /// Input-guard regression, wired through the whole ingest path (not just the FLV
    /// parser's unit tests). A legitimately-authenticated publisher that then sends an
    /// Enhanced-RTMP / multitrack tag (here an `ExVideoTagHeader` with the `IsExHeader` bit
    /// set and FourCC `hvc1`) must have its connection torn down, must never get that tag
    /// into the ring, and must leave the operator an actionable message.
    #[tokio::test]
    async fn ingest_rejects_enhanced_broadcasting_and_tears_down_the_connection() {
        let (shared, addr) = spawn_test_ingest("tok-eb").await;
        let s2 = shared.clone();

        tokio::time::timeout(Duration::from_secs(5), async move {
            let (mut stream, mut cs) = mini_obs_publish(addr, "tok-eb").await;
            assert!(
                s2.is_obs().await,
                "the publish should be live before the bad tag"
            );
            // An Enhanced-RTMP `ExVideoTagHeader`: IsExHeader bit (0x80) set + FourCC "hvc1"
            // (HEVC) - exactly what OBS's Enhanced Broadcasting emits, which Mora cannot pass
            // through and must reject rather than mangle.
            let body = Bytes::from({
                let mut v = vec![0x80u8 | 0x01];
                v.extend_from_slice(b"hvc1");
                v
            });
            write_client_results(
                &mut stream,
                vec![cs
                    .publish_video_data(body, RtmpTimestamp::new(0), false)
                    .unwrap()],
            )
            .await
            .unwrap();
            // The server must drop the connection: drain to EOF.
            let mut buf = [0u8; 512];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break, // torn down = rejected
                    Ok(_) => {}              // ignore any residual bytes
                }
            }
        })
        .await
        .expect("the Enhanced-RTMP reject flow timed out");

        assert_eq!(
            shared.engine.lock().await.stats().buffered_bytes,
            0,
            "the rejected Enhanced-RTMP tag must never reach the ring"
        );
        // The publisher connection surfaces its bail via `set_error` (it *was* the
        // publisher), so the operator sees the actionable message. Poll: `set_error` runs in
        // the connection task after `handle_ingest` returns.
        let mut err = None;
        for _ in 0..50 {
            if let Some(e) = shared.snapshot().await.error {
                err = Some(e);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let err = err.expect("the operator must see an error after an Enhanced-RTMP rejection");
        assert!(
            err.contains("Enhanced Broadcasting"),
            "the operator error must name Enhanced Broadcasting, got: {err}"
        );
        assert!(
            err.contains("hvc1"),
            "the operator error should name the offending codec, got: {err}"
        );
    }

    /// LOW-finding regression. The ingest is loopback-bound but not loopback-*trusted*: any
    /// local process can open a socket. A peer that connects and then never speaks used to
    /// pin the connection (and its slot) open indefinitely. A bounded handshake timeout now
    /// reaps it. Uses an injected 150ms timeout so the assertion is fast and wall-clock real.
    #[tokio::test]
    async fn ingest_drops_a_silent_connection_after_the_handshake_timeout() {
        let limits = IngestLimits {
            handshake_timeout: Duration::from_millis(150),
            ..IngestLimits::default()
        };
        let (_shared, addr) = spawn_test_ingest_limited("tok-silent", limits).await;

        // Connect and say nothing - never send C0/C1. The server's handshake read blocks,
        // the timeout fires, `handle_ingest` returns an error and drops the socket.
        let mut silent = TcpStream::connect(addr).await.unwrap();
        let mut buf = [0u8; 16];
        match tokio::time::timeout(Duration::from_secs(3), silent.read(&mut buf)).await {
            Ok(Ok(0)) => {}  // clean EOF: the server closed the idle connection
            Ok(Err(_)) => {} // reset: also closed
            Ok(Ok(n)) => panic!("expected the server to close the idle connection, read {n} bytes"),
            Err(_) => panic!("server did not drop the silent connection within 3s"),
        }
    }

    /// LOW-finding regression. The connection cap must bound a local flood WITHOUT ever
    /// disturbing the real publisher. With `max_conns: 1` the live OBS holds the sole slot;
    /// every extra local connection is dropped at accept (before any handler runs), so the
    /// publish - and the egress it drives - is untouched.
    #[tokio::test]
    async fn ingest_connection_cap_never_disturbs_the_live_publisher() {
        let limits = IngestLimits {
            max_conns: 1,
            ..IngestLimits::default()
        };
        let (shared, addr) = spawn_test_ingest_limited("tok-cap", limits).await;

        // The publisher takes the one and only slot. `mini_obs_publish` returns only after
        // the server accepted the publish, so the permit is definitely held past this point.
        let (_stream, _cs) =
            tokio::time::timeout(Duration::from_secs(5), mini_obs_publish(addr, "tok-cap"))
                .await
                .expect("publish timed out");
        assert!(shared.is_obs().await, "the publish should be live");

        // A flood of extra local connections past the cap. The OS completes each TCP
        // handshake, but our accept loop finds no slot and drops the socket immediately, so
        // no handler ever runs for them and none can touch the publisher's state.
        for _ in 0..5 {
            if let Ok(mut extra) = TcpStream::connect(addr).await {
                let mut b = [0u8; 8];
                let _ = extra.read(&mut b).await; // returns Ok(0): server closed it at accept
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert!(
            shared.is_obs().await,
            "the connection cap must not end the live publish"
        );
        let snap = shared.snapshot().await;
        assert!(
            snap.error.is_none(),
            "a capped connection must not raise a UI error, got {:?}",
            snap.error
        );
    }

    /// Regression: `rml_rtmp` returns results in wire order, so the drain
    /// must be FIFO. Draining LIFO replayed every multi-message batch backwards, which
    /// fed the ring buffer descending DTS - corrupting `last_dts` and breaking the
    /// "keyframes are DTS-ascending" precondition the seek logic relies on.
    ///
    /// Media payloads pass through byte-identically, so a marker byte per frame survives
    /// to the engine's output and exposes any reordering the timestamp rewriter would
    /// otherwise paper over.
    #[tokio::test]
    async fn ingest_preserves_wire_order_within_one_batch() {
        const GOPS: u32 = 2;
        const GOP_MS: u32 = 2000;
        const VIDEO_STEP_MS: u32 = 33;
        const AUDIO_STEP_MS: u32 = 21;

        let (shared, addr) = spawn_test_ingest("tok-order").await;

        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut stream, mut cs) = mini_obs_publish(addr, "tok-order").await;

            // Build the whole stream as one byte blob so the server sees it as a single
            // `handle_input` batch - the exact shape the LIFO drain used to reverse.
            let mut wire = Vec::new();
            fn push(r: ClientSessionResult, wire: &mut Vec<u8>) {
                if let ClientSessionResult::OutboundResponse(p) = r {
                    wire.extend_from_slice(&p.bytes);
                }
            }
            push(
                cs.publish_video_data(
                    Bytes::from(vec![0x17u8, 0x00, 0, 0, 0]),
                    RtmpTimestamp::new(0),
                    false,
                )
                .unwrap(),
                &mut wire,
            );
            push(
                cs.publish_audio_data(
                    Bytes::from(vec![0xAFu8, 0x00, 0x11, 0x90]),
                    RtmpTimestamp::new(0),
                    false,
                )
                .unwrap(),
                &mut wire,
            );
            let mut marker = 0u8;
            for g in 0..GOPS {
                let base = g * GOP_MS;
                let mut t = base;
                let mut first = true;
                while t < base + GOP_MS {
                    let body = vec![
                        if first { 0x17u8 } else { 0x27u8 },
                        0x01,
                        0,
                        0,
                        0,
                        0xDE,
                        marker,
                    ];
                    push(
                        cs.publish_video_data(Bytes::from(body), RtmpTimestamp::new(t), false)
                            .unwrap(),
                        &mut wire,
                    );
                    marker = marker.wrapping_add(1);
                    first = false;
                    t += VIDEO_STEP_MS;
                }
                let mut a = base;
                while a < base + GOP_MS {
                    push(
                        cs.publish_audio_data(
                            Bytes::from(vec![0xAFu8, 0x01, (a & 0xFF) as u8]),
                            RtmpTimestamp::new(a),
                            false,
                        )
                        .unwrap(),
                        &mut wire,
                    );
                    a += AUDIO_STEP_MS;
                }
            }
            stream.write_all(&wire).await.unwrap();
            stream.flush().await.unwrap();

            // Wait for the batch to settle: buffered size stable across two samples.
            let mut last = u64::MAX;
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let now = shared.engine.lock().await.stats().buffered_bytes;
                if now > 0 && now == last {
                    break;
                }
                last = now;
            }
        })
        .await
        .expect("publishing the batch timed out");

        // Drain at 1x and collect the video markers in emission order.
        let mut markers: Vec<u8> = Vec::new();
        let mut now = 0i64;
        while now <= 10_000 {
            for p in shared.engine.lock().await.poll(now) {
                if p.kind == PacketKind::Media && p.track == Track::Video {
                    markers.push(*p.payload.last().unwrap());
                }
            }
            now += 100;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        assert!(
            markers.len() >= 10,
            "expected the engine to emit buffered video, got {} frames",
            markers.len()
        );
        assert!(
            markers.windows(2).all(|w| w[0] < w[1]),
            "ingest must preserve wire order; markers were {markers:?}"
        );
    }

    // ---- mock Twitch sink: a minimal RTMP server the egress client publishes to ----

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct SinkState {
        metadata: std::sync::Mutex<Option<StreamMetadata>>,
        capture: bool,
        capture_prefix: Option<usize>,
        packets: std::sync::Mutex<Vec<(u16, Track, u32, Bytes)>>,
        /// When each captured packet arrived, index-aligned with `packets`.
        arrived: std::sync::Mutex<Vec<Instant>>,
        finished_at: std::sync::Mutex<Option<Instant>>,
        connects: AtomicUsize,
        video_tags: AtomicUsize,
        audio_tags: AtomicUsize,
        metadata_seen: AtomicBool,
        finished: AtomicBool,
    }

    /// Accept RTMP connections on `listener` as a stand-in for Twitch ingest: complete the
    /// handshake, accept connect + publish, and record what the egress client sends. If
    /// `close_after_first_media`, drop the connection on the first media tag (simulating a
    /// Twitch-side disconnect) so the reconnect path is exercised.
    fn spawn_mock_twitch(listener: TcpListener, close_after_first_media: bool) -> Arc<SinkState> {
        spawn_capturing_sink(listener, close_after_first_media, false)
    }

    fn spawn_capturing_sink(
        listener: TcpListener,
        close_after_first_media: bool,
        capture: bool,
    ) -> Arc<SinkState> {
        spawn_sampled_sink(listener, close_after_first_media, capture, None)
    }

    fn spawn_sampled_sink(
        listener: TcpListener,
        close_after_first_media: bool,
        capture: bool,
        capture_prefix: Option<usize>,
    ) -> Arc<SinkState> {
        let state = Arc::new(SinkState {
            capture,
            capture_prefix,
            ..SinkState::default()
        });
        let s2 = state.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                s2.connects.fetch_add(1, Ordering::SeqCst);
                let st = s2.clone();
                tokio::spawn(async move {
                    let _ = sink_conn(sock, st, close_after_first_media).await;
                });
            }
        });
        state
    }

    async fn sink_conn(
        mut stream: TcpStream,
        state: Arc<SinkState>,
        close_after_first_media: bool,
    ) -> Result<()> {
        let leftover = server_handshake(&mut stream).await?;
        let (mut session, initial) = ServerSession::new(ServerSessionConfig::new())?;
        if process_sink_results(
            &mut stream,
            &mut session,
            initial,
            &state,
            close_after_first_media,
        )
        .await?
        {
            return Ok(());
        }
        if !leftover.is_empty() {
            let r = session.handle_input(&leftover)?;
            if process_sink_results(
                &mut stream,
                &mut session,
                r,
                &state,
                close_after_first_media,
            )
            .await?
            {
                return Ok(());
            }
        }
        let mut buf = [0u8; 8192];
        loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            let r = session.handle_input(&buf[..n])?;
            if process_sink_results(
                &mut stream,
                &mut session,
                r,
                &state,
                close_after_first_media,
            )
            .await?
            {
                return Ok(());
            }
        }
    }

    /// Drive the sink's server session; returns `true` when the connection should close.
    async fn process_sink_results(
        stream: &mut TcpStream,
        session: &mut ServerSession,
        results: Vec<ServerSessionResult>,
        state: &Arc<SinkState>,
        close_after_first_media: bool,
    ) -> Result<bool> {
        // FIFO for the same reason as `process_server_results`: the sink counts tags and
        // must observe them in the order the egress client sent them.
        let mut queue: VecDeque<ServerSessionResult> = results.into();
        while let Some(result) = queue.pop_front() {
            match result {
                ServerSessionResult::OutboundResponse(packet) => {
                    write_bytes(stream, &packet.bytes).await?;
                }
                ServerSessionResult::RaisedEvent(event) => match event {
                    ServerSessionEvent::ConnectionRequested { request_id, .. } => {
                        queue.extend(session.accept_request(request_id)?);
                    }
                    ServerSessionEvent::PublishStreamRequested { request_id, .. } => {
                        queue.extend(session.accept_request(request_id)?);
                    }
                    ServerSessionEvent::StreamMetadataChanged { metadata, .. } => {
                        *state.metadata.lock().unwrap() = Some(metadata);
                        state.metadata_seen.store(true, Ordering::SeqCst);
                    }
                    ServerSessionEvent::PublishStreamFinished { .. } => {
                        state
                            .finished_at
                            .lock()
                            .unwrap()
                            .get_or_insert_with(Instant::now);
                        state.finished.store(true, Ordering::SeqCst);
                    }
                    ServerSessionEvent::VideoDataReceived {
                        data, timestamp, ..
                    } => {
                        if state.capture {
                            let mut packets = state.packets.lock().unwrap();
                            packets.push((
                                stream.peer_addr()?.port(),
                                Track::Video,
                                timestamp.value,
                                state.capture_prefix.map_or(data.clone(), |n| {
                                    Bytes::copy_from_slice(&data[..data.len().min(n)])
                                }),
                            ));
                            state.arrived.lock().unwrap().push(Instant::now());
                        }
                        state.video_tags.fetch_add(1, Ordering::SeqCst);
                        if close_after_first_media {
                            return Ok(true);
                        }
                    }
                    ServerSessionEvent::AudioDataReceived {
                        data, timestamp, ..
                    } => {
                        if state.capture {
                            let mut packets = state.packets.lock().unwrap();
                            packets.push((
                                stream.peer_addr()?.port(),
                                Track::Audio,
                                timestamp.value,
                                state.capture_prefix.map_or(data.clone(), |n| {
                                    Bytes::copy_from_slice(&data[..data.len().min(n)])
                                }),
                            ));
                            state.arrived.lock().unwrap().push(Instant::now());
                        }
                        state.audio_tags.fetch_add(1, Ordering::SeqCst);
                        if close_after_first_media {
                            return Ok(true);
                        }
                    }
                    _ => {}
                },
                ServerSessionResult::UnhandleableMessageReceived(_) => {}
            }
        }
        Ok(false)
    }

    /// A sink that completes the RTMP publish handshake and then goes silent: it accepts
    /// the connect + publish, then stops reading, so the egress client's TCP send window
    /// fills and its `write_all` parks. This is the "connected but not draining" stall that
    /// [`WRITE_TIMEOUT`] exists to catch. The tiny receive buffer makes the window close
    /// after only a few KB, so the stall trips regardless of the OS default socket-buffer
    /// size.
    fn spawn_stalling_sink(listener: TcpListener) -> Arc<SinkState> {
        let state = Arc::new(SinkState::default());
        let s2 = state.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                s2.connects.fetch_add(1, Ordering::SeqCst);
                let st = s2.clone();
                tokio::spawn(async move {
                    let _ = stalling_conn(sock, st).await;
                });
            }
        });
        state
    }

    async fn stalling_conn(mut stream: TcpStream, state: Arc<SinkState>) -> Result<()> {
        // Shrink the receive window so the publisher's writes back up after only a few KB
        // (best-effort: on failure the larger fixture payloads still fill the pipe).
        let _ = socket2::SockRef::from(&stream).set_recv_buffer_size(8 * 1024);
        let leftover = server_handshake(&mut stream).await?;
        let (mut session, initial) = ServerSession::new(ServerSessionConfig::new())?;
        let mut publishing =
            drive_until_publishing(&mut stream, &mut session, initial, &state).await?;
        if !publishing && !leftover.is_empty() {
            let r = session.handle_input(&leftover)?;
            publishing = drive_until_publishing(&mut stream, &mut session, r, &state).await?;
        }
        let mut buf = [0u8; 8192];
        while !publishing {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            let r = session.handle_input(&buf[..n])?;
            publishing = drive_until_publishing(&mut stream, &mut session, r, &state).await?;
        }
        // Publish accepted: go silent. Hold the socket open but never read again, so the
        // client's writes park until Mora's WRITE_TIMEOUT fires.
        tokio::time::sleep(Duration::from_secs(120)).await;
        Ok(())
    }

    /// Drive the sink's server session up to the point the publish is accepted, writing any
    /// outbound responses; returns `true` once publishing has been accepted.
    async fn drive_until_publishing(
        stream: &mut TcpStream,
        session: &mut ServerSession,
        results: Vec<ServerSessionResult>,
        state: &Arc<SinkState>,
    ) -> Result<bool> {
        let mut queue: VecDeque<ServerSessionResult> = results.into();
        let mut publishing = false;
        while let Some(result) = queue.pop_front() {
            match result {
                ServerSessionResult::OutboundResponse(packet) => {
                    write_bytes(stream, &packet.bytes).await?;
                }
                ServerSessionResult::RaisedEvent(event) => match event {
                    ServerSessionEvent::ConnectionRequested { request_id, .. } => {
                        queue.extend(session.accept_request(request_id)?);
                    }
                    ServerSessionEvent::PublishStreamRequested { request_id, .. } => {
                        queue.extend(session.accept_request(request_id)?);
                        state.metadata_seen.store(true, Ordering::SeqCst);
                        publishing = true;
                    }
                    _ => {}
                },
                ServerSessionResult::UnhandleableMessageReceived(_) => {}
            }
        }
        Ok(publishing)
    }

    /// Ingest one 2s GOP of interleaved video/audio media starting at `base` ms.
    ///
    /// The GOP's first video frame is an IDR keyframe (FLV VideoTagHeader byte
    /// `0x17` = FrameType 1 | CodecID 7); the rest are inter frames (`0x27`). This
    /// must match `is_idr`, because egress re-derives the wire keyframe flag from
    /// this byte (`b >> 4 == 1`) to arm each destination's timeline — so the two
    /// callers below share this one builder rather than each spelling the byte out.
    fn ingest_gop(engine: &mut RelayEngine, base: i64) {
        let mut units = Vec::new();
        let mut t = base;
        let mut first = true;
        while t < base + 2000 {
            units.push(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts: t,
                cts: 0,
                is_idr: first,
                payload: vec![
                    if first { 0x17 } else { 0x27 },
                    0x01,
                    0xDE,
                    0xAD,
                    (t & 0xFF) as u8,
                ],
            });
            first = false;
            t += 33;
        }
        let mut a = base;
        while a < base + 2000 {
            units.push(Ingest {
                track: Track::Audio,
                kind: PacketKind::Media,
                dts: a,
                cts: 0,
                is_idr: false,
                payload: vec![0xAF, 0x01, (a & 0xFF) as u8],
            });
            a += 21;
        }
        units.sort_by_key(|unit| unit.dts);
        for unit in units {
            engine.ingest(unit);
        }
    }

    /// Feed `gops` GOPs of headers + interleaved video/audio media straight into an engine.
    fn feed_engine(engine: &mut RelayEngine, gops: i64) {
        engine.ingest(Ingest {
            track: Track::Video,
            kind: PacketKind::VideoSeqHeader,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: vec![0x17, 0x00, 0, 0, 0],
        });
        engine.ingest(Ingest {
            track: Track::Audio,
            kind: PacketKind::AudioSeqHeader,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: vec![0xAF, 0x00, 0x11, 0x90],
        });
        for g in 0..gops {
            ingest_gop(engine, g * 2000);
        }
    }

    /// Keep a live engine fed the way OBS would: fresh 2s GOPs arriving at ~real
    /// time, starting at `start_base` ms. Returns a handle the caller aborts to
    /// stop it. Without a continuous publisher a delay-0 engine only ever exposes
    /// the single newest GOP (seek-to-live discards the older ones), so egress
    /// underruns the moment that ~2s drains — a fixture limit, not a relay fault,
    /// since a real publisher never stops sending. Feeding a touch faster than 1×
    /// keeps the live reader from starving without risking eviction in a short test.
    fn spawn_feeder(shared: Arc<Shared>, start_base: i64) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut base = start_base;
            loop {
                {
                    let mut e = shared.engine.lock().await;
                    ingest_gop(&mut e, base);
                }
                base += 2000;
                tokio::time::sleep(Duration::from_millis(1000)).await;
            }
        })
    }

    /// Like [`ingest_gop`] but with large per-tag payloads. A destination that stops
    /// reading fills the TCP send buffer (and so trips [`WRITE_TIMEOUT`]) in a second or
    /// two with these, versus the many minutes the 5-byte fixture tags would take. Only
    /// `payload[0]` matters to egress (the keyframe flag); the rest is padding.
    fn ingest_big_gop(engine: &mut RelayEngine, base: i64) {
        const PAD: usize = 32 * 1024;
        let mut units = Vec::new();
        let mut t = base;
        let mut first = true;
        while t < base + 2000 {
            let mut payload = vec![0u8; PAD];
            payload[0] = if first { 0x17 } else { 0x27 };
            payload[1] = 0x01;
            units.push(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts: t,
                cts: 0,
                is_idr: first,
                payload,
            });
            first = false;
            t += 33;
        }
        let mut a = base;
        while a < base + 2000 {
            let mut payload = vec![0u8; PAD];
            payload[0] = 0xAF;
            payload[1] = 0x01;
            units.push(Ingest {
                track: Track::Audio,
                kind: PacketKind::Media,
                dts: a,
                cts: 0,
                is_idr: false,
                payload,
            });
            a += 21;
        }
        units.sort_by_key(|unit| unit.dts);
        for unit in units {
            engine.ingest(unit);
        }
    }

    /// A [`spawn_feeder`] that feeds the large [`ingest_big_gop`] payloads.
    fn spawn_big_feeder(shared: Arc<Shared>, start_base: i64) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut base = start_base;
            loop {
                {
                    let mut e = shared.engine.lock().await;
                    ingest_big_gop(&mut e, base);
                }
                base += 2000;
                tokio::time::sleep(Duration::from_millis(1000)).await;
            }
        })
    }

    fn sink_core() -> Config {
        Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        }
    }

    /// A destination pointing at a mock sink on `addr`.
    fn test_target(name: &str, addr: std::net::SocketAddr) -> TargetSpec {
        TargetSpec {
            orientation: Orientation::Landscape,
            id: name.into(),
            name: name.to_string(),
            url: format!("rtmp://{}:{}/app/live_key", addr.ip(), addr.port()),
            enabled: true,
            vod_track: false,
        }
    }

    /// Start the production egress path - the same pool + pump [`RelayHandle::start`] uses.
    async fn spawn_test_egress(
        shared: &Arc<Shared>,
        targets: Vec<TargetSpec>,
    ) -> (Arc<EgressPool>, tokio::task::JoinHandle<()>) {
        let pool = EgressPool::new(shared.clone());
        pool.set_targets(targets).await.unwrap();
        let pump = crate::egress::spawn_pump(shared.clone(), pool.clone());
        (pool, pump)
    }

    /// Poll `cond` every 20 ms until it holds; `false` if `secs` elapse first.
    async fn wait_until(secs: u64, mut cond: impl FnMut() -> bool) -> bool {
        tokio::time::timeout(Duration::from_secs(secs), async {
            while !cond() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_ok()
    }

    /// End-to-end egress: the writer connects to a mock Twitch, and must (a) forward OBS's
    /// `onMetaData` on publish (so Twitch reports encoder/resolution, not "N/A"), and
    /// (b) then send paced media.
    #[tokio::test]
    async fn egress_forwards_metadata_then_media_to_twitch() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 3);
        }
        // OBS is "publishing" and its onMetaData is captured.
        shared.set_obs(true).await;
        let mut md = StreamMetadata::new();
        md.video_width = Some(1920);
        md.video_height = Some(1080);
        md.encoder = Some("obs-output".to_string());
        *shared.metadata.lock().await = Some(md);

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = spawn_mock_twitch(listener, false);
        let (pool, pump) = spawn_test_egress(&shared, vec![test_target("Twitch", addr)]).await;

        let ok = wait_until(10, || {
            sink.metadata_seen.load(Ordering::SeqCst) && sink.video_tags.load(Ordering::SeqCst) > 0
        })
        .await;
        pump.abort();
        pool.shutdown().await;

        assert!(
            ok,
            "egress must forward onMetaData and then send at least one video tag \
             (metadata_seen={}, video_tags={})",
            sink.metadata_seen.load(Ordering::SeqCst),
            sink.video_tags.load(Ordering::SeqCst)
        );
    }

    /// RTMP switches from its 24-bit chunk timestamp to Extended-Timestamp at
    /// 0xFFFFFF. Drive that boundary through the real OBS-facing ServerSession,
    /// delay engine and destination-facing ClientSession without waiting five hours.
    #[tokio::test]
    async fn extended_timestamp_boundary_stays_continuous_through_relay_and_wire() {
        const BASE: u32 = 0x00FF_FF00;
        let core = Config {
            default_delay_secs: 0,
            max_delay_secs: 60,
            ..Config::default()
        };
        let shared = Arc::new(Shared::new(RelayEngine::new(&core)));
        let sink_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let sink_addr = sink_listener.local_addr().unwrap();
        let sink = spawn_capturing_sink(sink_listener, false, true);
        let (pool, pump) = spawn_test_egress(&shared, vec![test_target("Twitch", sink_addr)]).await;
        let ingest_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let ingest_addr = ingest_listener.local_addr().unwrap();
        let ingest = spawn_ingest(
            ingest_listener,
            shared.clone(),
            pool.clone(),
            Arc::new("boundary-token".into()),
            IngestLimits::default(),
        );
        let (mut obs, mut client) = mini_obs_publish(ingest_addr, "boundary-token").await;
        let first = RtmpTimestamp::new(BASE);
        write_client_results(
            &mut obs,
            vec![
                client
                    .publish_video_data(Bytes::from_static(&[0x17, 0, 0, 0, 0]), first, false)
                    .unwrap(),
                client
                    .publish_audio_data(Bytes::from_static(&[0xAF, 0, 0x11, 0x90]), first, false)
                    .unwrap(),
                client
                    .publish_video_data(Bytes::from_static(&[0x17, 1, 0, 0, 0, 0xA1]), first, false)
                    .unwrap(),
                client
                    .publish_audio_data(Bytes::from_static(&[0xAF, 1, 0xA1]), first, false)
                    .unwrap(),
            ],
        )
        .await
        .unwrap();
        assert!(
            wait_until(8, || {
                let packets = sink.packets.lock().unwrap();
                [Track::Video, Track::Audio].iter().all(|track| {
                    packets
                        .iter()
                        .any(|(_, t, _, data)| t == track && data.get(1) == Some(&1))
                })
            })
            .await,
            "the first media on both tracks must reach the sink"
        );

        let second = RtmpTimestamp::new(BASE + 2000);
        write_client_results(
            &mut obs,
            vec![
                client
                    .publish_video_data(
                        Bytes::from_static(&[0x17, 1, 0, 0, 0, 0xA2]),
                        second,
                        false,
                    )
                    .unwrap(),
                client
                    .publish_audio_data(Bytes::from_static(&[0xAF, 1, 0xA2]), second, false)
                    .unwrap(),
            ],
        )
        .await
        .unwrap();
        assert!(
            wait_until(8, || {
                let packets = sink.packets.lock().unwrap();
                [Track::Video, Track::Audio].iter().all(|track| {
                    packets
                        .iter()
                        .filter(|(_, t, _, data)| t == track && data.get(1) == Some(&1))
                        .count()
                        >= 2
                })
            })
            .await,
            "both tracks must carry media beyond the extended-timestamp boundary"
        );

        let gop_ms = shared.engine.lock().await.stats().observed_gop_ms;
        let (video_input, audio_input) = {
            let unwrap = shared.ts_unwrap.lock().await;
            (
                unwrap.0[Track::Video.index()].prev,
                unwrap.0[Track::Audio.index()].prev,
            )
        };
        let packets = sink.packets.lock().unwrap().clone();
        ingest.shutdown().await;
        pump.abort();
        pool.shutdown().await;

        assert_eq!(video_input, Some(BASE + 2000));
        assert_eq!(audio_input, Some(BASE + 2000));
        assert_eq!(gop_ms, 2000, "input keyframe DTS must remain continuous");
        for track in [Track::Video, Track::Audio] {
            let stamps: Vec<u32> = packets
                .iter()
                .filter(|(_, t, _, data)| *t == track && data.get(1) == Some(&1))
                .map(|(_, _, dts, _)| *dts)
                .collect();
            assert!(
                stamps
                    .windows(2)
                    .all(|w| w[0] <= w[1] && w[1] - w[0] <= 2500),
                "{track:?} output DTS jumped at the boundary: {stamps:?}"
            );
        }
    }

    /// Multistreaming: two destinations carry the same delayed stream at the same time,
    /// each on its own connection, its own publish handshake and its own wire timeline.
    /// One engine, one pump, N sinks - the whole point of the feature.
    #[tokio::test]
    async fn egress_fans_out_to_two_destinations_at_once() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 4);
        }
        shared.set_obs(true).await;
        let mut md = StreamMetadata::new();
        md.encoder = Some("obs-output".to_string());
        *shared.metadata.lock().await = Some(md);

        let l1 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let a1 = l1.local_addr().unwrap();
        let l2 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let a2 = l2.local_addr().unwrap();
        let twitch = spawn_mock_twitch(l1, false);
        let tiktok = spawn_mock_twitch(l2, false);

        let (pool, pump) = spawn_test_egress(
            &shared,
            vec![test_target("Twitch", a1), test_target("TikTok", a2)],
        )
        .await;

        let both = wait_until(20, || {
            twitch.video_tags.load(Ordering::SeqCst) > 0
                && twitch.audio_tags.load(Ordering::SeqCst) > 0
                && tiktok.video_tags.load(Ordering::SeqCst) > 0
                && tiktok.audio_tags.load(Ordering::SeqCst) > 0
        })
        .await;
        let snaps = pool.snapshots().await;
        pump.abort();
        pool.shutdown().await;

        assert!(
            both,
            "both destinations must receive media (twitch v/a = {}/{}, tiktok v/a = {}/{})",
            twitch.video_tags.load(Ordering::SeqCst),
            twitch.audio_tags.load(Ordering::SeqCst),
            tiktok.video_tags.load(Ordering::SeqCst),
            tiktok.audio_tags.load(Ordering::SeqCst),
        );
        assert!(
            twitch.metadata_seen.load(Ordering::SeqCst)
                && tiktok.metadata_seen.load(Ordering::SeqCst),
            "every destination gets its own onMetaData"
        );
        assert_eq!(snaps.len(), 2, "the UI must see both rows");
        assert!(
            snaps.iter().all(|s| s.state == "live"),
            "both rows should read live, got {snaps:?}"
        );
    }

    /// The failure-isolation promise of multistreaming: a destination that is down (or
    /// mistyped) must not cost you the one that is up. TikTok refusing connections cannot
    /// end the Twitch broadcast.
    #[tokio::test]
    async fn a_dead_destination_does_not_stop_a_live_one() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 4);
        }
        shared.set_obs(true).await;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let good = listener.local_addr().unwrap();
        let sink = spawn_mock_twitch(listener, false);
        // Bind then drop: nothing is listening on this port, so connects are refused.
        let dead = {
            let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            l.local_addr().unwrap()
        };

        let (pool, pump) = spawn_test_egress(
            &shared,
            vec![test_target("Twitch", good), test_target("TikTok", dead)],
        )
        .await;

        // Model OBS still publishing: keep the engine fed past the initial 4 GOPs so
        // "does the live one keep flowing?" is a real question, not one the fixture
        // answers by simply running dry mid-test.
        let feeder = spawn_feeder(Arc::clone(&shared), 8000);

        let flowing = wait_until(10, || sink.video_tags.load(Ordering::SeqCst) > 0).await;
        assert!(flowing, "the reachable destination must go live");

        // Let the dead destination fail and retry a few times.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let tags_before = sink.video_tags.load(Ordering::SeqCst);
        let still_flowing =
            wait_until(10, || sink.video_tags.load(Ordering::SeqCst) > tags_before).await;
        let snaps = pool.snapshots().await;
        feeder.abort();
        pump.abort();
        pool.shutdown().await;

        assert!(
            still_flowing,
            "the live destination must keep receiving media while the other retries"
        );
        let twitch = snaps.iter().find(|s| s.name == "Twitch").unwrap();
        let tiktok = snaps.iter().find(|s| s.name == "TikTok").unwrap();
        assert_eq!(
            twitch.state, "live",
            "reachable destination should read live"
        );
        assert!(twitch.error.is_none(), "a live row must not show an error");
        assert_ne!(
            tiktok.state, "live",
            "the refused destination must not read live"
        );
        assert!(
            tiktok.error.is_some(),
            "the failing destination must surface its own error"
        );
    }

    /// Regression: a destination that connects but then stops
    /// draining (a stalled TCP send window) must not park its writer forever. Before the
    /// `WRITE_TIMEOUT` fix the row sat at "live" while the pump dropped ~107 packets/s and
    /// recovery waited on the OS TCP timeout (minutes). The writer must instead fail on the
    /// timeout, surface an error, and retry - while a *healthy* destination keeps flowing
    /// the entire time (the whole point of per-destination isolation).
    #[tokio::test]
    async fn a_stalled_destination_times_out_without_freezing_a_healthy_one() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            // Sequence headers + a few large GOPs so the stalling writer has the volume it
            // needs to fill the pipe quickly.
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::VideoSeqHeader,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: vec![0x17, 0x00, 0, 0, 0],
            });
            e.ingest(Ingest {
                track: Track::Audio,
                kind: PacketKind::AudioSeqHeader,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: vec![0xAF, 0x00, 0x11, 0x90],
            });
            for g in 0..3 {
                ingest_big_gop(&mut e, g * 2000);
            }
        }
        shared.set_obs(true).await;

        let l_good = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let good = l_good.local_addr().unwrap();
        let healthy = spawn_mock_twitch(l_good, false);

        let l_stall = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let stall_addr = l_stall.local_addr().unwrap();
        let stalled = spawn_stalling_sink(l_stall);

        let (pool, pump) = spawn_test_egress(
            &shared,
            vec![
                test_target("Twitch", good),
                test_target("TikTok", stall_addr),
            ],
        )
        .await;
        // Keep both destinations fed with volume for the length of the test.
        let feeder = spawn_big_feeder(Arc::clone(&shared), 6000);

        // The healthy destination must go live and receive media.
        let healthy_live = wait_until(10, || healthy.video_tags.load(Ordering::SeqCst) > 0).await;
        assert!(healthy_live, "the healthy destination must go live");
        assert!(
            stalled.metadata_seen.load(Ordering::SeqCst)
                || wait_until(5, || stalled.metadata_seen.load(Ordering::SeqCst)).await,
            "the stalling destination must accept the publish before it goes silent"
        );

        // Measure healthy throughput across the whole stall window.
        let tags_before = healthy.video_tags.load(Ordering::SeqCst);

        // The stalled destination must trip the write timeout and leave "live" with an
        // error - on its own schedule, without the healthy one waiting on it. Poll the
        // snapshot (async) rather than a sink atomic. Bound well past WRITE_TIMEOUT (12s).
        let mut recovered = false;
        for _ in 0..250 {
            let snaps = pool.snapshots().await;
            if let Some(t) = snaps.iter().find(|s| s.name == "TikTok") {
                if t.state != "live" && t.error.is_some() {
                    recovered = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // The healthy destination must have kept receiving media the whole time.
        let healthy_kept_flowing = wait_until(10, || {
            healthy.video_tags.load(Ordering::SeqCst) > tags_before
        })
        .await;

        let snaps = pool.snapshots().await;
        feeder.abort();
        pump.abort();
        pool.shutdown().await;

        assert!(
            recovered,
            "the stalled destination must time out and surface an error, not sit at \"live\""
        );
        assert!(
            healthy_kept_flowing,
            "the healthy destination must keep receiving media while the other stalls"
        );
        let stall_row = snaps.iter().find(|s| s.name == "TikTok").unwrap();
        assert!(
            stall_row.dropped > 0,
            "a stalled destination drops packets while its writer is parked"
        );
        let healthy_row = snaps.iter().find(|s| s.name == "Twitch").unwrap();
        assert_eq!(
            healthy_row.state, "live",
            "the healthy destination reads live"
        );
        assert!(
            healthy_row.error.is_none(),
            "a live destination must not show an error"
        );
    }

    /// Sequence headers and enough large GOPs that a stalled peer's window fills quickly.
    async fn big_stream() -> Arc<Shared> {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            for (track, kind, payload) in [
                (
                    Track::Video,
                    PacketKind::VideoSeqHeader,
                    vec![0x17, 0x00, 0, 0, 0],
                ),
                (
                    Track::Audio,
                    PacketKind::AudioSeqHeader,
                    vec![0xAF, 0x00, 0x11, 0x90],
                ),
            ] {
                e.ingest(Ingest {
                    track,
                    kind,
                    dts: 0,
                    cts: 0,
                    is_idr: false,
                    payload,
                });
            }
            for g in 0..3 {
                ingest_big_gop(&mut e, g * 2000);
            }
        }
        shared.set_obs(true).await;
        shared
    }

    /// A service that accepts the publish and then stops reading must not read as `live`:
    /// not while its write is stuck, and not on the reconnects that stall again. It reads as
    /// `live` again once it has really kept taking video.
    #[tokio::test]
    async fn a_stalled_output_never_reads_live_until_it_takes_video_again() {
        let shared = big_stream().await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = Arc::new(SinkState::default());
        let state = sink.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let nth = state.connects.fetch_add(1, Ordering::SeqCst);
                let st = state.clone();
                tokio::spawn(async move {
                    let _ = if nth < 2 {
                        stalling_conn(sock, st).await
                    } else {
                        sink_conn(sock, st, false).await
                    };
                });
            }
        });
        let (pool, pump) = spawn_test_egress(&shared, vec![test_target("TikTok", addr)]).await;
        let feeder = spawn_big_feeder(Arc::clone(&shared), 6000);

        let started = Instant::now();
        let mut seen: Vec<(&'static str, Duration)> = Vec::new();
        while started.elapsed() < Duration::from_secs(60) {
            let shown = pool.snapshots().await[0].state;
            if seen.last().is_none_or(|(last, _)| *last != shown) {
                seen.push((shown, started.elapsed()));
                if shown == "live" && seen.len() > 3 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        feeder.abort();
        pump.abort();
        pool.shutdown().await;

        let live: Vec<_> = seen.iter().filter(|(state, _)| *state == "live").collect();
        let stalled: Vec<_> = seen
            .iter()
            .filter(|(state, _)| *state == "stalled")
            .collect();
        assert_eq!(
            live.len(),
            2,
            "live only at the start and at the end: {seen:?}"
        );
        assert_eq!(stalled.len(), 2, "both stalled sessions say so: {seen:?}");
        assert!(
            stalled[0].1 - live[0].1 < Duration::from_secs(5),
            "the first stall shows within seconds: {seen:?}"
        );
        assert_eq!(seen.last().unwrap().0, "live", "{seen:?}");
        assert_eq!(sink.connects.load(Ordering::SeqCst), 3);
    }

    /// Switching off an output whose service stopped reading must not wait out the 12 s
    /// `WRITE_TIMEOUT` its writer is parked in, and must not disturb the healthy output.
    #[tokio::test]
    async fn switching_off_a_stalled_output_ends_its_writer_within_the_stop_grace() {
        let shared = big_stream().await;
        let l_good = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let good = l_good.local_addr().unwrap();
        let healthy = spawn_mock_twitch(l_good, false);
        let l_stall = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let stall_addr = l_stall.local_addr().unwrap();
        let _stalled = spawn_stalling_sink(l_stall);
        let (pool, pump) = spawn_test_egress(
            &shared,
            vec![
                test_target("Twitch", good),
                test_target("TikTok", stall_addr),
            ],
        )
        .await;
        let feeder = spawn_big_feeder(Arc::clone(&shared), 6000);
        // Packets only drop for a live output once its writer has stopped taking them.
        let mut parked = false;
        for _ in 0..500 {
            if pool.snapshots().await[1].dropped > 0 {
                parked = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(parked, "the stalled writer must be parked in a write");

        let writer_exists = pool.writer_probe(1).await;
        let tags_before = healthy.video_tags.load(Ordering::SeqCst);
        let connects_before = healthy.connects.load(Ordering::SeqCst);
        let mut off = test_target("TikTok", stall_addr);
        off.enabled = false;
        let asked = Instant::now();
        pool.set_targets(vec![test_target("Twitch", good), off])
            .await
            .unwrap();
        let returned = asked.elapsed();
        let gone = wait_until(20, || !writer_exists()).await;
        let took = asked.elapsed();
        let kept = wait_until(10, || {
            healthy.video_tags.load(Ordering::SeqCst) > tags_before
        })
        .await;
        let row = pool.snapshots().await[1].state;
        feeder.abort();
        pump.abort();
        pool.shutdown().await;

        assert_eq!(row, "off");
        assert!(gone && took < crate::egress::STOP_GRACE + Duration::from_secs(1));
        assert!(returned < Duration::from_millis(500), "{returned:?}");
        assert!(kept, "the healthy output must keep receiving video");
        assert_eq!(healthy.connects.load(Ordering::SeqCst), connects_before);
    }

    /// When a destination drops the connection, its writer must reconnect (not give up):
    /// the mock sink closes after the first media tag, and the relay must establish a
    /// second connection.
    #[tokio::test]
    async fn egress_reconnects_after_twitch_drops() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 10);
        }
        shared.set_obs(true).await;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Sink drops the connection on the first media tag it receives.
        let sink = spawn_mock_twitch(listener, true);
        let (pool, pump) = spawn_test_egress(&shared, vec![test_target("Twitch", addr)]).await;

        let reconnected = wait_until(15, || sink.connects.load(Ordering::SeqCst) >= 2).await;
        pump.abort();
        pool.shutdown().await;

        assert!(
            reconnected,
            "egress must reconnect after the destination drops (connects={})",
            sink.connects.load(Ordering::SeqCst)
        );
    }

    /// The pump-cadence counter measures how late the pump ran while it was sending, and
    /// nothing else: a stall is one long interval, while time with no live destination is
    /// not an interval at all (otherwise every reconnect would read as a scheduling stall).
    #[tokio::test]
    async fn pump_cadence_records_a_stall_but_not_time_without_a_live_destination() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        shared.set_obs(true).await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _sink = spawn_mock_twitch(listener, false);
        let target = test_target("Twitch", addr);
        let (pool, pump) = spawn_test_egress(&shared, vec![target.clone()]).await;
        let ticks = || shared.cadence.summary().ticks;
        assert!(
            wait_until(10, || ticks() > 20).await,
            "the pump never went live"
        );

        // 1.5 s with no live destination, then the destination comes back.
        pool.set_targets(Vec::new()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let before = ticks();
        pool.set_targets(vec![target]).await.unwrap();
        assert!(
            wait_until(10, || ticks() > before + 20).await,
            "no live ticks after re-adding"
        );
        let idle = shared.cadence.summary();
        assert!(
            idle.max_ms < 1_000,
            "idle time was measured as a tick: {idle:?}"
        );

        // A 300 ms stall: hold the gate the pump takes on every tick.
        {
            let _gate = shared.input_gate.lock().await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let after = ticks();
        assert!(
            wait_until(10, || ticks() > after + 5).await,
            "the pump did not resume"
        );
        let stalled = shared.cadence.summary();
        pump.abort();
        pool.shutdown().await;
        assert!(stalled.max_ms >= 250, "{stalled:?}");
        assert!(stalled.late >= 1, "{stalled:?}");
    }

    /// When OBS stops, every destination must END its publish gracefully (send a
    /// `deleteStream`, which the sink surfaces as `PublishStreamFinished`) rather than
    /// just dropping the socket - otherwise the service freezes on the last frame.
    #[tokio::test]
    async fn egress_ends_publish_gracefully_when_obs_stops() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 3);
        }
        shared.set_obs(true).await;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = spawn_mock_twitch(listener, false);
        let (pool, pump) = spawn_test_egress(&shared, vec![test_target("Twitch", addr)]).await;

        // Wait until the publish is live and media is flowing.
        let flowing = wait_until(10, || sink.video_tags.load(Ordering::SeqCst) > 0).await;
        assert!(flowing, "media should be flowing before OBS stops");

        // OBS stops.
        shared.set_obs(false).await;
        let ended = wait_until(5, || sink.finished.load(Ordering::SeqCst)).await;
        pump.abort();
        pool.shutdown().await;

        assert!(
            ended,
            "egress must send a graceful deleteStream when OBS stops (Twitch would \
             otherwise freeze on the last frame)"
        );
    }

    /// Removing a destination must end only that publish. Editing destination #2 while
    /// live is a normal thing to do, and it must not interrupt #1.
    #[tokio::test]
    async fn removing_one_destination_leaves_the_other_live() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        {
            let mut e = shared.engine.lock().await;
            feed_engine(&mut e, 6);
        }
        shared.set_obs(true).await;

        let l1 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let a1 = l1.local_addr().unwrap();
        let l2 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let a2 = l2.local_addr().unwrap();
        let keep = spawn_mock_twitch(l1, false);
        let drop_me = spawn_mock_twitch(l2, false);

        let (pool, pump) = spawn_test_egress(
            &shared,
            vec![test_target("Twitch", a1), test_target("TikTok", a2)],
        )
        .await;
        let both = wait_until(20, || {
            keep.video_tags.load(Ordering::SeqCst) > 0
                && drop_me.video_tags.load(Ordering::SeqCst) > 0
        })
        .await;
        assert!(both, "both destinations must be live before one is removed");

        let keep_connects = keep.connects.load(Ordering::SeqCst);
        let tags_before = keep.video_tags.load(Ordering::SeqCst);
        pool.set_targets(vec![test_target("Twitch", a1)])
            .await
            .unwrap();

        let removed = wait_until(5, || drop_me.finished.load(Ordering::SeqCst)).await;
        let survived =
            wait_until(10, || keep.video_tags.load(Ordering::SeqCst) > tags_before).await;
        let snaps = pool.snapshots().await;
        pump.abort();
        pool.shutdown().await;

        assert!(
            removed,
            "the removed destination must get a graceful deleteStream"
        );
        assert!(
            survived,
            "the kept destination must keep streaming without a break"
        );
        assert_eq!(
            keep.connects.load(Ordering::SeqCst),
            keep_connects,
            "the kept destination must not have reconnected"
        );
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].name, "Twitch");
    }

    /// The stream key is backend-only. `TargetSnapshot` is the only
    /// destination type that crosses the IPC boundary to the webview, and `TargetSpec`'s
    /// `Debug` is what a log line or a panic message would print.
    #[tokio::test]
    async fn destination_snapshots_and_logs_never_expose_the_stream_key() {
        const KEY: &str = "live_supersecret_key";
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        let pool = EgressPool::new(shared);
        // `enabled: false` keeps this test off the network: no writer task is spawned.
        let spec = TargetSpec {
            orientation: crate::egress::Orientation::Landscape,
            id: "destination".into(),
            name: "Twitch".into(),
            url: format!("rtmp://ingest.example.com/app/{KEY}"),
            enabled: false,
            vod_track: false,
        };
        assert!(
            !format!("{spec:?}").contains(KEY),
            "TargetSpec's Debug must redact the stream key"
        );
        pool.set_targets(vec![spec]).await.unwrap();

        let snaps = pool.snapshots().await;
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].host, "ingest.example.com");
        assert_eq!(
            snaps[0].state, "off",
            "a disabled destination is not connected"
        );
        assert!(
            !format!("{snaps:?}").contains(KEY),
            "a UI snapshot must never carry the stream key"
        );
    }

    /// Same invariant one layer down: `EgressTarget` holds the parsed key, so anything
    /// that formats it (a `tracing` field, a panic message) must see a redaction.
    #[test]
    fn egress_target_debug_redacts_the_key() {
        let t = parse_rtmp_url("rtmp://jfk.contribute.live-video.net/app/live_secret").unwrap();
        let s = format!("{t:?}");
        assert!(
            !s.contains("live_secret"),
            "Debug leaked the stream key: {s}"
        );
        assert!(s.contains("jfk.contribute.live-video.net"));
    }

    /// A mistyped destination must be rejected before anything is torn down: the whole
    /// list is validated first, so a bad edit cannot interrupt a working broadcast.
    #[tokio::test]
    async fn a_bad_destination_list_is_rejected_without_touching_the_others() {
        let shared = Arc::new(Shared::new(RelayEngine::new(&sink_core())));
        let pool = EgressPool::new(shared);
        let good = TargetSpec {
            orientation: crate::egress::Orientation::Landscape,
            id: "good".into(),
            name: "Twitch".into(),
            url: "rtmp://a.example.com/app/k".into(),
            enabled: false,
            vod_track: false,
        };
        pool.set_targets(vec![good.clone()]).await.unwrap();

        let err = pool
            .set_targets(vec![
                good.clone(),
                TargetSpec {
                    orientation: crate::egress::Orientation::Landscape,
                    id: "bad".into(),
                    name: "TikTok".into(),
                    url: "https://not-rtmp".into(),
                    enabled: false,
                    vod_track: false,
                },
            ])
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("TikTok"),
            "the error must name the offending destination: {err:#}"
        );

        let too_many: Vec<TargetSpec> = (0..crate::egress::MAX_TARGETS + 1)
            .map(|i| TargetSpec {
                orientation: crate::egress::Orientation::Landscape,
                id: format!("id-{i}"),
                name: format!("dest {i}"),
                url: format!("rtmp://a.example.com/app/k{i}"),
                enabled: false,
                vod_track: false,
            })
            .collect();
        assert!(
            pool.set_targets(too_many).await.is_err(),
            "the destination count must be capped"
        );

        let snaps = pool.snapshots().await;
        assert_eq!(
            snaps.len(),
            1,
            "a rejected edit must leave the existing destinations alone"
        );
        assert_eq!(snaps[0].name, "Twitch");
    }
}
