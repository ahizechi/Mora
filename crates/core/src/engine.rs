//! The delay engine - composes [`buffer`](crate::buffer), [`timestamp`](crate::timestamp)
//! and [`delay`](crate::delay) into one splice/emit pipeline.
//!
//! Responsibilities:
//! - **Record** incoming media into the ring; **cache** the AVC/AAC sequence headers
//!   and `onMetaData` (never re-encoded, re-sent on every splice).
//! - On a delay change (or a forced eviction cut), **seek** the read cursor to an IDR
//!   and mark a splice: the next emit re-sends the cached headers and rebases
//!   timestamps through the [`Rewriter`](crate::timestamp::Rewriter).
//! - **Emit** paced packets at 1× via the [`Pacer`](crate::delay::Pacer), rewriting
//!   DTS/PTS. Media **payloads are passed through byte-for-byte** - the relay only
//!   time-shifts.
//!
//! It is pure and clock-injected: [`poll`](RelayEngine::poll) takes the monotonic time,
//! so the whole add/remove/pace pipeline is deterministic and unit-testable offline.

use crate::buffer::{Packet, RingBuffer, Track};
use crate::config::Config;
use crate::delay::{DriftCorrector, Pacer, CATCH_UP_CEILING_MS};
use crate::timestamp::{ResidualCarry, Rewriter};

/// Role of an ingested/emitted unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    /// Encoded media (video NALU / audio frame).
    Media,
    /// AVC sequence header (SPS/PPS).
    VideoSeqHeader,
    /// AAC sequence header (`AudioSpecificConfig`) of the unit's audio track.
    AudioSeqHeader,
    /// `onMetaData` script data.
    Metadata,
}

/// A unit handed to the engine from the ingest side.
#[derive(Debug, Clone)]
pub struct Ingest {
    pub track: Track,
    pub kind: PacketKind,
    /// Unwrapped source DTS (ms).
    pub dts: i64,
    /// Composition time (video); 0 otherwise.
    pub cts: i32,
    /// True only for a spliceable video IDR.
    pub is_idr: bool,
    pub payload: Vec<u8>,
}

/// A unit the engine wants written to the egress socket, with rewritten timing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutPacket {
    pub track: Track,
    pub kind: PacketKind,
    pub dts: i64,
    pub pts: i64,
    pub payload: Vec<u8>,
}

/// Live counters for observability.
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Media `OutPacket`s emitted since this engine started (headers/metadata excluded).
    pub emitted: u64,
    pub header_resends: u64,
    pub splices: u64,
    pub forced_cuts: u64,
    pub evicted_gops: u64,
    /// Times a pending splice had to hard-cut forward to the next IDR because the
    /// cursor was left mid-GOP (see [`RelayEngine::poll`]). Normally 0; a rising count
    /// means something is arming splices off a keyframe.
    pub splice_resyncs: u64,
    /// How far behind the live input the output is. `0` before output starts.
    pub current_delay_ms: i64,
    /// Output has begun for this broadcast (see [`RelayEngine::hold_remaining_ms`]).
    pub output_started: bool,
    /// Time until output can start at the requested delay; `0` once started.
    pub hold_remaining_ms: i64,
    /// OBS stopped and only the buffered tail remains to be sent.
    pub input_ended: bool,
    /// Buffered content still to be sent, in ms of airtime. While input has ended this is
    /// how long until the broadcast finishes.
    pub remaining_ms: i64,
    /// The deepest delay the ring can currently satisfy (distance from the head back to
    /// the oldest buffered IDR). While a requested delay is still being reached, this is
    /// what climbs; `current_delay_ms` stays flat at the capped value until the sticky
    /// ramp completes it. Drives the UI's "building buffer" readout.
    pub reachable_delay_ms: i64,
    pub buffered_bytes: u64,
    /// The ring's byte capacity (`max_delay × rate × headroom`). Paired with
    /// `buffered_bytes` it is what lets the UI show occupancy as a fraction rather than a
    /// bare byte count, which on its own tells the operator nothing about how close the
    /// buffer is to evicting.
    pub capacity_bytes: u64,
    pub achievable_max_delay_ms: i64,
    pub input_bytes_per_sec: u64,
    /// Measured keyframe interval of the incoming stream (see
    /// [`RingBuffer::observed_gop_ms`](crate::buffer::RingBuffer::observed_gop_ms)). `0` until two
    /// keyframes have arrived. Reported, never enforced: a long GOP is for the
    /// operator to fix in OBS, and Mora's job is to say so rather than to alter the stream.
    pub observed_gop_ms: i64,
    pub correction_ppm: i64,
    pub residual_ms: i64,
    /// Times output fell more than [`CATCH_UP_CEILING_MS`] behind schedule with media waiting
    /// and restarted its schedule instead of catching up. Each one permanently added its
    /// lateness to the viewer delay, so it is reported, never silent.
    pub timing_resets: u64,
    /// Lateness given up by those restarts, in ms (the delay they added).
    pub timing_reset_ms: u64,
    /// How far output is behind its 1× schedule right now, in ms. Normally under a frame;
    /// after a scheduling stall it shrinks as output catches up at no more than 1.25×.
    pub behind_ms: i64,
    /// Times the timestamp rewriter's defensive monotonic clamp fired. Should stay 0.
    pub monotonic_corrections: u64,
}

/// The sequence headers one OBS publish (input epoch) was encoded with.
#[derive(Debug, Default)]
struct EpochHeaders {
    /// DTS of the epoch's first buffered media packet; `None` until it arrives.
    start: Option<i64>,
    video: Option<Vec<u8>>,
    audio: Option<Vec<u8>>,
    vod_audio: Option<Vec<u8>>,
    metadata: Option<Vec<u8>>,
}

/// The gap inserted between two epochs is never shorter than this, so both tracks stay
/// strictly increasing even when the new publish starts within a frame of the old one.
const MIN_EPOCH_GAP_MS: i64 = 100;

/// The delay engine.
#[derive(Debug)]
pub struct RelayEngine {
    config: Config,
    buffer: RingBuffer,
    rewriter: Rewriter,
    pacer: Pacer,
    corrector: DriftCorrector,
    /// Accumulated A/V snap residual across splices (observability).
    residual: ResidualCarry,

    /// Sequence headers per input epoch, oldest first. A new OBS publish that continues a
    /// broadcast (see [`continue_input`](Self::continue_input)) appends a set, so the old
    /// epoch's buffered tail is still sent under the headers it was encoded with and the new
    /// epoch's media under its own.
    epochs: std::collections::VecDeque<EpochHeaders>,
    /// Start DTS of the epoch whose headers were last sent, so the emit loop knows when the
    /// cursor crosses into a later epoch.
    emitting_epoch: Option<i64>,
    /// Added to every media DTS of the current epoch so a continued broadcast keeps one
    /// monotonic, wall-clock-shaped timeline across OBS publishes.
    epoch_dts_offset: i64,
    /// Set by [`continue_input`](Self::continue_input): the DTS the next epoch's first media
    /// packet maps to. Consumed by the first media ingest.
    pending_join_dts: Option<i64>,
    /// No more input is coming for the buffered content (OBS stopped). Output may drain
    /// the tail, but nothing may seek backward and replay what already aired.
    input_ended: bool,
    /// The viewer delay when input ended, reported while the tail drains (viewers stay
    /// that far behind until the last packet airs).
    ended_delay_ms: i64,
    /// How long the packet at the cursor still has to wait before it is due, as of the last
    /// poll. Normally under a frame; across the pause between two input epochs it is the
    /// rest of that pause, and the delay viewers get includes it.
    pending_wait_ms: i64,

    /// The delay in force. Lowered, for this broadcast only, when the ring cannot hold it.
    target_delay_ms: i64,
    /// The delay the user last asked for; what the next broadcast starts from.
    chosen_delay_ms: i64,
    max_delay_ms: i64,
    /// One keyframe interval (GOP) in ms. Splice granularity, and the margin the
    /// sticky-target ramp uses so normal drift never re-triggers it.
    gop_ms: i64,
    /// A splice (cursor jump) is pending: the next emit resends headers and rebases.
    pending_splice: bool,
    /// Finish a requested return to Live when the next input IDR arrives.
    live_cut_pending: bool,
    /// The delay changed while the cursor was still in an earlier input epoch than the newest
    /// one (OBS away, or only just back). The new epoch joins after the old tail and the
    /// outage, so it can start later than the new target asks for; see
    /// [`maybe_cut_to_target`](Self::maybe_cut_to_target).
    settle_after_join: bool,
    /// The pending splice may end a pause between epochs: restart the pacing schedule on it.
    restart_pacing: bool,
    /// After an audio-snapped splice, the IDR's source DTS: video before it is stale
    /// (pre-IDR) and dropped by the emit loop until the IDR is reached.
    splice_floor: Option<i64>,
    /// Output has begun for this broadcast. With a non-zero target, nothing is emitted
    /// until the ring holds the whole delay, so viewers never see the start live.
    started: bool,

    /// Total media `OutPacket`s emitted by [`poll`](Self::poll) over this engine's life.
    /// Headers/metadata are excluded so it matches the CLI's `emitted` count and answers
    /// "is the engine actually producing output" during a live run.
    emitted: u64,
    header_resends: u64,
    forced_cuts: u64,
    evicted_gops: u64,
    splice_resyncs: u64,
    timing_resets: u64,
    timing_reset_ms: u64,
    behind_ms: i64,
}

impl RelayEngine {
    pub fn new(config: &Config) -> Self {
        let target = config.default_delay_secs as i64 * 1000;
        let max = config.max_delay_secs as i64 * 1000;
        // Video min spacing: assume 60fps worst case (16 ms). Audio: nominal AAC frame.
        let rewriter = Rewriter::new(16, crate::timestamp::AAC_FRAME_MS_NOMINAL);
        // Correction: deadband half a GOP, ramp over a GOP, cap 2000 ppm (0.2 %).
        let gop_ms = config.keyframe_interval_secs.max(1) as i64 * 1000;
        let corrector = DriftCorrector::new(target, gop_ms / 2, gop_ms, 2000);
        let mut buffer = RingBuffer::new(config.ring_capacity_bytes());
        buffer.set_retention_ms(max + gop_ms * crate::config::MIN_HEADROOM_GOPS as i64);
        RelayEngine {
            config: config.clone(),
            buffer,
            rewriter,
            pacer: Pacer::new(2000),
            corrector,
            residual: ResidualCarry::new(),
            epochs: std::collections::VecDeque::from([EpochHeaders::default()]),
            emitting_epoch: None,
            epoch_dts_offset: 0,
            pending_join_dts: None,
            input_ended: false,
            ended_delay_ms: 0,
            pending_wait_ms: 0,
            target_delay_ms: target,
            chosen_delay_ms: target,
            max_delay_ms: max,
            gop_ms,
            pending_splice: false,
            live_cut_pending: false,
            settle_after_join: false,
            restart_pacing: false,
            splice_floor: None,
            started: false,
            emitted: 0,
            header_resends: 0,
            forced_cuts: 0,
            evicted_gops: 0,
            splice_resyncs: 0,
            timing_resets: 0,
            timing_reset_ms: 0,
            behind_ms: 0,
        }
    }

    /// Start a new input epoch without carrying media or measurements from the previous
    /// broadcast. Destination-only reconnects must use `on_reconnect` instead.
    pub fn reset_input(&mut self) {
        let chosen = self.chosen_delay_ms;
        *self = Self::new(&self.config);
        self.set_delay_ms(chosen);
    }

    /// Continue the current broadcast with a new input epoch (OBS published again while
    /// the previous epoch's tail was still being sent).
    ///
    /// The buffered tail is kept and still drains under its own sequence headers; the new
    /// epoch's media is appended after it on the same timeline, `gap_ms` (the wall-clock
    /// time OBS was away) after the last buffered packet. Viewers therefore see the tail,
    /// a pause as long as the outage, and then the new epoch at the same delay - nothing is
    /// dropped or replayed. Its first keyframe goes through the header-resend path.
    pub fn continue_input(&mut self, gap_ms: i64) {
        self.pending_join_dts = Some(self.buffer.head_dts() + gap_ms.max(MIN_EPOCH_GAP_MS));
        if self
            .epochs
            .back()
            .is_some_and(|epoch| epoch.start.is_none())
        {
            self.epochs.pop_back();
        }
        self.epochs.push_back(EpochHeaders::default());
        // `input_ended` stays set until the new epoch's first media arrives: until then the
        // head has not moved, and re-enabling the ramp would replay the draining tail.
    }

    /// OBS stopped publishing: no more media will arrive for this epoch. The buffered tail
    /// may still drain at 1×, but the engine stops every backward seek (the sticky ramp and
    /// delay increases) so nothing that already aired is replayed. If output had not started
    /// yet, it may now start from the oldest buffered keyframe.
    pub fn end_input(&mut self) {
        if !self.input_ended {
            self.ended_delay_ms = if self.started {
                self.effective_delay_ms()
            } else {
                self.target_delay_ms
            };
        }
        self.input_ended = true;
        // A cut to live still waiting for its keyframe happens once OBS is back.
        self.settle_after_join |= self.live_cut_pending;
        self.live_cut_pending = false;
    }

    /// Delay viewers get for the packet at the cursor: its distance from the live head plus
    /// the time it still waits for its pacing slot.
    fn effective_delay_ms(&self) -> i64 {
        self.buffer.current_delay_ms() + self.pending_wait_ms
    }

    fn note_wait(&mut self, now_ms: i64, out_dts: i64) {
        self.pending_wait_ms = self
            .pacer
            .due_at(out_dts)
            .map_or(0, |due| (due - now_ms).max(0));
    }

    /// Whether the packet at output DTS `out_dts` may be emitted now.
    ///
    /// After a scheduling stall the pacer keeps its phase and repays the backlog at no more
    /// than 1.25×, so a hiccup costs no lasting delay. Only beyond
    /// [`CATCH_UP_CEILING_MS`] does the schedule restart from this packet - which keeps the
    /// lateness as extra delay - and that is counted whenever media was waiting behind it.
    /// With nothing buffered (live input that itself arrived late) a restart holds nothing
    /// back, so it is not an event viewers can see.
    fn ready(&mut self, now_ms: i64, out_dts: i64) -> bool {
        let late = self.pacer.lateness_ms(now_ms, out_dts);
        if late > CATCH_UP_CEILING_MS {
            if self.buffer.has_backlog() {
                self.timing_resets += 1;
                self.timing_reset_ms += late as u64;
            }
            self.pacer.restart_at(now_ms, out_dts);
            self.behind_ms = 0;
        } else {
            self.behind_ms = late;
        }
        self.pacer.is_due(now_ms, out_dts)
    }

    /// Whether output has begun for this broadcast.
    pub fn output_started(&self) -> bool {
        self.started
    }

    /// How long until output can start at the requested delay: `0` once it has started or
    /// when no delay is requested. While this is positive, nothing reaches viewers.
    pub fn hold_remaining_ms(&self) -> i64 {
        if self.started || self.target_delay_ms == 0 {
            return 0;
        }
        (self.target_delay_ms - self.buffer.reachable_delay_ms()).max(0)
    }

    /// Whether every buffered packet has been emitted (the reader has met the writer).
    pub fn drained(&self) -> bool {
        !self.started || (self.buffer.is_underrun() && !self.pending_splice)
    }

    /// Feed one ingested unit. Headers/metadata are cached; media is buffered.
    pub fn ingest(&mut self, unit: Ingest) {
        match unit.kind {
            PacketKind::VideoSeqHeader => self.current_epoch().video = Some(unit.payload),
            PacketKind::AudioSeqHeader if unit.track == Track::VodAudio => {
                self.current_epoch().vod_audio = Some(unit.payload)
            }
            PacketKind::AudioSeqHeader => self.current_epoch().audio = Some(unit.payload),
            PacketKind::Metadata => self.current_epoch().metadata = Some(unit.payload),
            PacketKind::Media => {
                if let Some(join) = self.pending_join_dts.take() {
                    self.epoch_dts_offset = join - unit.dts;
                    self.input_ended = false;
                }
                let dts = unit.dts + self.epoch_dts_offset;
                if self.current_epoch().start.is_none() {
                    self.current_epoch().start = Some(dts);
                }
                self.buffer
                    .set_retention_ms(self.max_delay_ms + self.headroom_ms());
                let report = self.buffer.push(Packet {
                    track: unit.track,
                    dts,
                    cts: unit.cts,
                    is_idr: unit.is_idr,
                    payload: unit.payload,
                });
                if report.evicted_gops > 0 {
                    self.evicted_gops += report.evicted_gops as u64;
                    // An epoch whose media has all been evicted no longer needs its headers.
                    let oldest = self.buffer.oldest_dts();
                    while self.epochs.len() > 1
                        && self.epochs[1]
                            .start
                            .is_some_and(|s| oldest.is_none_or(|o| s <= o))
                    {
                        self.epochs.pop_front();
                    }
                }
                // A forced eviction cut moved the cursor → splice + resend headers.
                if report.forced_cut_to_dts.is_some() {
                    self.forced_cuts += 1;
                    self.pending_splice = true;
                }
                if self.live_cut_pending && unit.is_idr && !self.input_ended {
                    if matches!(
                        self.buffer.seek_to_live(),
                        crate::buffer::SeekOutcome::Moved { .. }
                    ) {
                        self.pending_splice = true;
                    }
                    self.live_cut_pending = false;
                }
                if !self.started && !self.input_ended && self.ring_nearly_full() {
                    // The opening delay will never be held: lower it now. Destinations connect
                    // only when it is, and `poll` runs only once they have.
                    let achievable = self.achievable_max_delay_ms();
                    if self.target_delay_ms > achievable {
                        self.retarget(achievable);
                    }
                }
            }
        }
    }

    /// The ring has used the room [`achievable_max_delay_ms`](Self::achievable_max_delay_ms)
    /// counts on, so its measured bitrate spans everything the ring can hold.
    fn ring_nearly_full(&self) -> bool {
        self.buffer.buffered_bytes() as f64 * (1.0 + crate::config::HEADROOM_FRAC)
            >= self.buffer.capacity_bytes() as f64
    }

    /// Request a delay in milliseconds (clamped to `[0, max]`). Seeks the cursor and
    /// arms a splice; the change lands on the next IDR.
    pub fn set_delay_ms(&mut self, delay_ms: i64) {
        self.set_delay_within_ms(delay_ms, self.max_delay_ms);
    }

    /// [`set_delay_ms`](Self::set_delay_ms) with a tighter limit for this broadcast, so two
    /// inputs land on the same delay. The request itself is what the next broadcast starts
    /// from ([`chosen_delay_ms`](Self::chosen_delay_ms)).
    pub fn set_delay_within_ms(&mut self, delay_ms: i64, limit_ms: i64) {
        self.chosen_delay_ms = delay_ms.clamp(0, self.max_delay_ms);
        self.retarget(self.chosen_delay_ms.min(limit_ms));
    }

    /// Aim for `delay_ms` as far as the ring allows, leaving the user's choice alone.
    fn retarget(&mut self, delay_ms: i64) {
        let target = delay_ms.clamp(0, self.achievable_max_delay_ms());
        let previous_target = self.target_delay_ms;
        self.target_delay_ms = target;
        self.corrector.set_target_ms(target);
        self.settle_after_join = self.input_ended || self.newest_epoch_ahead();
        if target == 0 && self.started && !self.input_ended {
            // Keep the delayed picture flowing until a fresh IDR can take us to live in one cut.
            self.live_cut_pending |=
                previous_target > 0 || self.effective_delay_ms() > self.gop_ms / 2;
            return;
        }
        self.live_cut_pending = false;
        // Before output starts, `poll` seats the cursor once the ring holds the target.
        if !self.started {
            if self.input_ended {
                self.ended_delay_ms = target;
            }
            return;
        }
        // While the tail drains after OBS stopped, only a forward cut is allowed: moving
        // back would replay seconds that have already aired.
        let outcome = if target == 0 {
            self.buffer.seek_to_live()
        } else if self.input_ended {
            self.buffer.seek_forward_to_delay(target)
        } else {
            self.buffer.seek_to_delay(target)
        };
        // Only a cursor that actually moved warrants a splice. Arming one for an
        // `Unchanged` seek costs a needless header resend at best, and at the live edge
        // (cursor mid-GOP, nothing to jump to) used to stall egress until eviction swept
        // the cursor - minutes of dead air.
        if matches!(outcome, crate::buffer::SeekOutcome::Moved { .. }) {
            self.pending_splice = true;
            // A rewind past an outage adds the outage to the delay.
            self.settle_after_join |= self.newest_epoch_ahead();
            self.restart_pacing |= self.settle_after_join;
        }
    }

    /// The current target delay in ms.
    pub fn target_delay_ms(&self) -> i64 {
        self.target_delay_ms
    }

    /// The delay the user asked for. The target is lower when the bitrate leaves no room for
    /// it; it is never raised back during the broadcast, because viewers would see a replay.
    pub fn chosen_delay_ms(&self) -> i64 {
        self.chosen_delay_ms
    }

    fn headroom_ms(&self) -> i64 {
        self.gop_ms.max(self.buffer.observed_gop_ms()) * crate::config::MIN_HEADROOM_GOPS as i64
    }

    fn input_bytes_per_sec(&self) -> u64 {
        let span = self.buffer.span_ms();
        if span < self.gop_ms * 2 {
            return 0;
        }
        self.buffer.buffered_bytes().saturating_mul(1000) / span as u64
    }

    pub fn achievable_max_delay_ms(&self) -> i64 {
        let rate = self.input_bytes_per_sec();
        if rate == 0 {
            return self.max_delay_ms;
        }
        let retained_ms = (self.buffer.capacity_bytes() as f64 * 1000.0
            / (rate as f64 * (1.0 + crate::config::HEADROOM_FRAC)))
            as i64;
        let limit = (retained_ms - self.headroom_ms()).clamp(0, self.max_delay_ms);
        if limit == self.max_delay_ms {
            limit
        } else {
            limit / self.gop_ms * self.gop_ms
        }
    }

    /// Sticky target: complete a delay that couldn't be reached when it was set.
    ///
    /// When the user asks for N s of delay but the ring has buffered fewer than N s of
    /// history, [`set_delay_ms`](Self::set_delay_ms) can only seek to the oldest IDR - a
    /// *partial* delay. Rather than leave the request silently capped forever, we keep
    /// the target armed and let history accumulate; the moment the ring can satisfy the
    /// full target we jump straight to it, in **one** splice.
    ///
    /// One jump, deliberately - not a ramp of many small ones. Re-seeking every tick as
    /// history trickles in would replay the same oldest GOP on a loop (the reader is
    /// pulled back to it, emits ~2 s, is pulled back again): viewers would see a
    /// stutter, not a smooth fill. Reaching a *larger* delay always costs one replay of
    /// the difference (airtime is conserved); we spend it once, when the airtime
    /// finally exists.
    ///
    /// Guards keep this from firing in normal operation:
    /// - only ever *increases* delay toward the target (`target > 0`, and current short
    ///   of it by **more than a full GOP** - so drift inside the corrector's ±½-GOP
    ///   deadband can never re-trigger a jump);
    /// - only when the **whole** target is reachable, so we land on it directly instead
    ///   of on an intermediate depth that would need a second jump;
    /// - never while a splice is already pending (don't stack jumps).
    fn maybe_ramp_to_target(&mut self) {
        if self.target_delay_ms == 0 || self.pending_splice || self.input_ended {
            return;
        }
        let current = self.effective_delay_ms();
        if self.target_delay_ms - current > self.gop_ms
            && self.buffer.reachable_delay_ms() >= self.target_delay_ms
        {
            if let crate::buffer::SeekOutcome::Moved { .. } =
                self.buffer.seek_to_delay(self.target_delay_ms)
            {
                self.pending_splice = true;
                self.settle_after_join |= self.newest_epoch_ahead();
                self.restart_pacing |= self.settle_after_join;
            }
        }
    }

    /// Whether the cursor has yet to pass the start of the newest input epoch. Parked on that
    /// start it may still be waiting out the pause.
    fn newest_epoch_ahead(&self) -> bool {
        self.epochs.len() > 1
            && self
                .epochs
                .back()
                .and_then(|epoch| epoch.start)
                .is_none_or(|start| {
                    self.buffer.head_dts() - self.buffer.current_delay_ms() <= start
                })
    }

    /// Reach a delay that was changed around an OBS outage.
    ///
    /// A continued broadcast plays the old tail, a pause as long as the outage, then the new
    /// epoch ([`continue_input`](Self::continue_input)). That keeps an unchanged delay, but a
    /// delay lowered meanwhile would never be reached: nothing else moves the cursor forward.
    /// Once a keyframe gives the target within one GOP, cut to it in one splice, dropping the
    /// rest of the pause. An unchanged delay never comes here, so its tail airs in full.
    fn maybe_cut_to_target(&mut self) {
        if !self.settle_after_join || self.pending_splice || self.input_ended {
            return;
        }
        // The configured GOP, not the measured one: just after a join the two newest keyframes
        // sit on either side of the outage, so the measurement includes it.
        let gop = self.gop_ms;
        let settled = if self.target_delay_ms == 0 {
            gop / 2
        } else {
            gop
        };
        if self.effective_delay_ms() - self.target_delay_ms <= settled {
            self.settle_after_join = self.newest_epoch_ahead();
            return;
        }
        // Across the outage the nearest keyframe is the old tail's: wait for the new epoch's.
        if self
            .buffer
            .forward_delay_ms(self.target_delay_ms)
            .is_some_and(|delay| delay - self.target_delay_ms <= gop)
        {
            // The cursor may already be parked on that keyframe, waiting out the pause.
            self.buffer.seek_forward_to_delay(self.target_delay_ms);
            self.pending_splice = true;
            self.settle_after_join = false;
            self.restart_pacing = true;
        }
    }

    /// Drive the engine at monotonic time `now_ms`; returns everything due to be sent.
    pub fn poll(&mut self, now_ms: i64) -> Vec<OutPacket> {
        let achievable = self.achievable_max_delay_ms();
        if self.target_delay_ms > achievable {
            self.retarget(achievable);
        }
        // Start once the first keyframe exists - and, with a delay requested, only once the
        // ring holds the whole delay. Starting earlier would send the opening seconds live
        // and then replay them when the delay was finally reached (a packet leaves only
        // once `now − enqueue ≥ delay`). If input ended first, send what was recorded.
        if !self.started {
            if self.target_delay_ms > 0
                && !self.input_ended
                && self.buffer.reachable_delay_ms() < self.target_delay_ms
            {
                return Vec::new();
            }
            let outcome = if self.target_delay_ms == 0 {
                self.buffer.seek_to_live()
            } else {
                self.buffer.seek_to_delay(self.target_delay_ms)
            };
            match outcome {
                crate::buffer::SeekOutcome::NoKeyframe => return Vec::new(),
                _ => {
                    self.started = true;
                    self.pending_splice = true;
                }
            }
        }

        self.maybe_ramp_to_target();
        self.maybe_cut_to_target();

        let mut out = Vec::new();
        loop {
            // Resolve a pending splice before looking at pacing.
            if self.pending_splice {
                // A splice can only land on an IDR, and the cursor only advances by
                // emitting - so a splice armed while the cursor sits mid-GOP would stall
                // the reader forever. Hard-cut forward to the next buffered IDR instead;
                // if none has arrived yet, wait (the writer is still recording, so this
                // resolves within one GOP). Safety net for the whole deadlock class -
                // `on_reconnect` at zero delay is the realistic trigger.
                if !self.buffer.cursor_is_idr() {
                    match self.buffer.seek_forward_to_idr() {
                        crate::buffer::SeekOutcome::Moved { .. } => self.splice_resyncs += 1,
                        _ => break,
                    }
                }
                let vfirst = self.buffer.first_dts_from_cursor(Track::Video);
                // A/V snap: start audio at the AAC frame nearest-but-not-after the
                // IDR. `snap_audio_before_cursor` moves the cursor back onto that frame; the
                // stale pre-IDR video between it and the IDR is dropped via `splice_floor`.
                // If no earlier audio is buffered, fall back to the first audio at/after the
                // IDR (no floor needed).
                let afirst = match vfirst {
                    Some(v) => match self
                        .buffer
                        .snap_audio_before_cursor(v, self.epoch_start_for(v).unwrap_or(i64::MIN))
                    {
                        Some(a) => {
                            self.splice_floor = Some(v);
                            Some(a)
                        }
                        None => {
                            self.splice_floor = None;
                            self.buffer.first_dts_from_cursor(Track::Audio)
                        }
                    },
                    None => {
                        self.splice_floor = None;
                        self.buffer.first_dts_from_cursor(Track::Audio)
                    }
                };
                // OBS stamps both audio tracks alike, so the VOD track simply starts at its
                // first frame from the snapped cursor, under the same shared offset.
                let vod_first = self.buffer.first_dts_from_cursor(Track::VodAudio);
                self.rewriter.splice(vfirst, afirst, vod_first);
                // Per-splice A/V snap residual (IDR − audio start), accumulated so lip-sync
                // drift is observable. Nearest-but-not-after keeps this in
                // `[0, one AAC frame)`.
                if let (Some(v), Some(a)) = (vfirst, afirst) {
                    self.residual.add(v - a);
                }
                // Headers ride the first emitted packet's output DTS (the snapped audio, at
                // or before the IDR) so they never carry a later timestamp than the media.
                let first_src = [vfirst, afirst, vod_first].into_iter().flatten().min();
                let hdr_out_dts = first_src.map(|d| d + self.rewriter.offset()).unwrap_or(0);
                // The headers belong to the keyframe's epoch.
                let epoch_src = vfirst.or(afirst).unwrap_or(self.buffer.head_dts());
                self.emit_headers(epoch_src, hdr_out_dts, &mut out);
                // Nothing left during the pause this splice ends: that is not lateness to repay
                // at the catch-up rate, which would undercut the delay just reached.
                if std::mem::take(&mut self.restart_pacing)
                    && self.pacer.lateness_ms(now_ms, hdr_out_dts) > 0
                {
                    self.pacer.restart_at(now_ms, hdr_out_dts);
                }
                self.pending_splice = false;
            }

            // Peek the cursor packet's timing first (no payload clone until it's due).
            let (track, dts, is_idr) = match self.buffer.peek_read() {
                Some(p) => (p.track, p.dts, p.is_idr),
                None => {
                    self.pending_wait_ms = 0;
                    self.behind_ms = 0;
                    break; // underrun
                }
            };
            // Crossing into a later input epoch: its media was encoded under different
            // sequence headers, so it may only start on its first keyframe, with those
            // headers resent first. The shared timeline already carries the
            // gap, so no rebase is needed.
            let epoch = self.epoch_start_for(dts);
            if epoch != self.emitting_epoch {
                if !is_idr {
                    self.buffer.advance_read();
                    continue;
                }
                let out_dts = dts + self.rewriter.offset();
                if !self.ready(now_ms, out_dts) {
                    self.note_wait(now_ms, out_dts);
                    break;
                }
                self.splice_floor = None;
                self.emit_headers(dts, out_dts, &mut out);
            }
            // After an audio-snapped splice, drop the stale pre-IDR video (`dts < floor`)
            // that sits between the snapped audio and the IDR; the interleaved audio in
            // that window is emitted normally. The floor closes once the IDR is reached.
            if let Some(floor) = self.splice_floor {
                if track == Track::Video {
                    if dts < floor {
                        self.buffer.advance_read();
                        continue;
                    }
                    self.splice_floor = None;
                }
            }
            let prospective_out = dts + self.rewriter.offset();
            if !self.ready(now_ms, prospective_out) {
                self.note_wait(now_ms, prospective_out);
                break;
            }
            let (cts, payload) = match self.buffer.peek_read() {
                Some(p) => (p.cts, p.payload.clone()),
                None => break,
            };
            let ts = self.rewriter.rewrite(track, dts, cts);
            out.push(OutPacket {
                track,
                kind: PacketKind::Media,
                dts: ts.dts,
                pts: ts.pts,
                payload,
            });
            self.emitted += 1;
            self.pending_wait_ms = 0;
            self.buffer.advance_read();
        }

        // Occupancy-drift correction for the next tick (phase-continuous).
        let measured = self.effective_delay_ms();
        self.pacer
            .set_correction_ppm(self.corrector.correction_ppm(measured), now_ms);
        out
    }

    fn current_epoch(&mut self) -> &mut EpochHeaders {
        if self.epochs.is_empty() {
            self.epochs.push_back(EpochHeaders::default());
        }
        self.epochs.back_mut().expect("at least one epoch")
    }

    /// The epoch a buffered packet at `dts` belongs to, identified by its start DTS.
    fn epoch_start_for(&self, dts: i64) -> Option<i64> {
        self.epochs
            .iter()
            .rev()
            .filter_map(|e| e.start)
            .find(|&s| s <= dts)
            .or_else(|| self.epochs.front().and_then(|e| e.start))
    }

    /// Emit metadata and the sequence headers of the epoch holding `src_dts`, stamped at
    /// output DTS `at_dts`.
    fn emit_headers(&mut self, src_dts: i64, at_dts: i64, out: &mut Vec<OutPacket>) {
        let epoch = self.epoch_start_for(src_dts);
        self.emitting_epoch = epoch;
        let set = self
            .epochs
            .iter()
            .rev()
            .find(|e| e.start.is_some() && e.start == epoch)
            .or_else(|| self.epochs.front());
        let (video, audio, vod_audio, metadata) = match set {
            Some(e) => (
                e.video.clone(),
                e.audio.clone(),
                e.vod_audio.clone(),
                e.metadata.clone(),
            ),
            None => (None, None, None, None),
        };
        let mut any = false;
        if let Some(m) = metadata {
            out.push(OutPacket {
                track: Track::Video,
                kind: PacketKind::Metadata,
                dts: at_dts,
                pts: at_dts,
                payload: m,
            });
            any = true;
        }
        if let Some(v) = video {
            out.push(OutPacket {
                track: Track::Video,
                kind: PacketKind::VideoSeqHeader,
                dts: at_dts,
                pts: at_dts,
                payload: v,
            });
            any = true;
        }
        for (track, header) in [(Track::Audio, audio), (Track::VodAudio, vod_audio)] {
            if let Some(a) = header {
                out.push(OutPacket {
                    track,
                    kind: PacketKind::AudioSeqHeader,
                    dts: at_dts,
                    pts: at_dts,
                    payload: a,
                });
                any = true;
            }
        }
        if any {
            self.header_resends += 1;
        }
    }

    /// Reset for a fresh egress session after a socket reconnect: re-base the
    /// pacing clock, restart the output timeline near 0 (a new Twitch publish must not
    /// continue from the old large DTS), and force a header resend so the new socket
    /// gets seq headers before media.
    pub fn on_reconnect(&mut self) {
        self.pacer.reset();
        self.rewriter.reset();
        self.splice_floor = None;
        // Before output starts, `poll` seats the cursor itself once the delay is buffered.
        if !self.started {
            return;
        }
        // While the tail drains, never seek back: that would replay what already aired. The
        // pending splice resyncs forward to the next keyframe instead.
        if self.input_ended {
            self.pending_splice = true;
            return;
        }
        // Re-seek to an IDR for the current delay so the pending splice can resolve.
        // At zero delay the cursor is normally already past the newest IDR and this seek
        // cannot move it; `poll` then hard-cuts forward to the next IDR rather than
        // stalling mid-GOP - the reconnect "deadlock".
        let _ = if self.target_delay_ms == 0 {
            self.buffer.seek_to_live()
        } else {
            self.buffer.seek_to_delay(self.target_delay_ms)
        };
        self.pending_splice = true;
    }

    /// Snapshot the observability counters.
    pub fn stats(&self) -> Stats {
        Stats {
            emitted: self.emitted,
            header_resends: self.header_resends,
            splices: self.rewriter.splices(),
            forced_cuts: self.forced_cuts,
            evicted_gops: self.evicted_gops,
            splice_resyncs: self.splice_resyncs,
            // Nothing has reached viewers before output starts, so no delay is being applied.
            current_delay_ms: if !self.started {
                0
            } else if self.input_ended {
                self.ended_delay_ms
            } else {
                self.effective_delay_ms()
            },
            remaining_ms: if self.started {
                self.buffer.current_delay_ms() + self.pending_wait_ms
            } else {
                0
            },
            output_started: self.started,
            hold_remaining_ms: self.hold_remaining_ms(),
            input_ended: self.input_ended,
            reachable_delay_ms: self.buffer.reachable_delay_ms(),
            buffered_bytes: self.buffer.buffered_bytes(),
            capacity_bytes: self.buffer.capacity_bytes(),
            achievable_max_delay_ms: self.achievable_max_delay_ms(),
            input_bytes_per_sec: self.input_bytes_per_sec(),
            observed_gop_ms: self.buffer.observed_gop_ms(),
            correction_ppm: self.pacer.correction_ppm(),
            residual_ms: self.residual.total_ms(),
            timing_resets: self.timing_resets,
            timing_reset_ms: self.timing_reset_ms,
            behind_ms: self.behind_ms,
            monotonic_corrections: self.rewriter.monotonic_corrections(),
        }
    }
}

// unit: frame-exact engine rules under an injected clock.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    // ---- synthetic stream builder ----

    const FPS: i64 = 30;
    const VFRAME_MS: i64 = 1000 / FPS; // 33
    const AFRAME_MS: i64 = 21; // ~AAC @ 48k
    const GOP_MS: i64 = 2000;

    fn headers() -> Vec<Ingest> {
        vec![
            Ingest {
                track: Track::Video,
                kind: PacketKind::Metadata,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: b"META".to_vec(),
            },
            Ingest {
                track: Track::Video,
                kind: PacketKind::VideoSeqHeader,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: b"SPSPPS".to_vec(),
            },
            Ingest {
                track: Track::Audio,
                kind: PacketKind::AudioSeqHeader,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: b"ASC".to_vec(),
            },
        ]
    }

    /// Media (no headers) for a single GOP at index `g`, on the same DTS timeline
    /// [`stream`] uses: interleaved video (33 ms) + audio (21 ms) at ~`payload` bytes
    /// per video frame. Lets a test continue a stream past its priming GOPs (e.g. to
    /// drive a high-bitrate overrun) without re-emitting headers or restarting DTS.
    fn gop_media(g: i64, payload: usize) -> Vec<Ingest> {
        let mut v = Vec::new();
        let base = g * GOP_MS;
        // video frames for this GOP
        let mut t = base;
        let mut first = true;
        while t < base + GOP_MS {
            v.push(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts: t,
                cts: 0,
                is_idr: first,
                payload: vec![(g as u8).wrapping_add(t as u8); payload],
            });
            first = false;
            t += VFRAME_MS;
        }
        // audio frames for this GOP
        let mut a = base;
        while a < base + GOP_MS {
            v.push(Ingest {
                track: Track::Audio,
                kind: PacketKind::Media,
                dts: a,
                cts: 0,
                is_idr: false,
                payload: vec![0xA0u8.wrapping_add(a as u8); payload / 4],
            });
            a += AFRAME_MS;
        }
        v
    }

    /// Build `gops` GOPs of interleaved video (33 ms) + audio (21 ms) at ~payload bytes.
    fn stream(gops: i64, payload: usize) -> Vec<Ingest> {
        let mut v = headers();
        for g in 0..gops {
            v.extend(gop_media(g, payload));
        }
        v
    }

    fn cfg(default_delay: u32, max_delay: u32) -> Config {
        Config {
            default_delay_secs: default_delay,
            max_delay_secs: max_delay,
            ..Config::default()
        }
    }

    /// Assert per-track output DTS is strictly increasing across a whole output stream.
    fn assert_monotonic(out: &[OutPacket]) {
        let mut last = [i64::MIN; Track::COUNT];
        for p in out {
            if p.kind != PacketKind::Media {
                continue;
            }
            let i = p.track.index();
            assert!(
                p.dts > last[i],
                "out DTS must strictly increase per track ({:?}: {} !> {})",
                p.track,
                p.dts,
                last[i]
            );
            last[i] = p.dts;
        }
    }

    /// Drive the engine over simulated time, collecting all output.
    fn drain(engine: &mut RelayEngine, until_ms: i64, step_ms: i64) -> Vec<OutPacket> {
        let mut all = Vec::new();
        let mut now = 0;
        while now <= until_ms {
            all.extend(engine.poll(now));
            now += step_ms;
        }
        all
    }

    #[test]
    fn fixed_delay_emits_headers_then_paced_monotonic_media() {
        let mut e = RelayEngine::new(&cfg(4, 60));
        for u in stream(10, 40) {
            e.ingest(u);
        }
        let out = drain(&mut e, 25_000, 20);
        assert_monotonic(&out);
        // First emitted units are the resent headers before any media.
        let first_media = out
            .iter()
            .position(|p| p.kind == PacketKind::Media)
            .unwrap();
        let kinds: Vec<_> = out[..first_media].iter().map(|p| p.kind).collect();
        assert!(kinds.contains(&PacketKind::VideoSeqHeader));
        assert!(kinds.contains(&PacketKind::AudioSeqHeader));
        assert!(e.stats().header_resends >= 1);
    }

    #[test]
    fn media_payloads_pass_through_byte_identical() {
        // The relay only time-shifts: every emitted media payload must equal the
        // ingested one (no re-encode).
        let ingest = stream(6, 32);
        let mut e = RelayEngine::new(&cfg(2, 60));
        for u in ingest.clone() {
            e.ingest(u);
        }
        let out = drain(&mut e, 20_000, 15);
        for track in [Track::Video, Track::Audio] {
            assert!(
                out.iter()
                    .any(|packet| packet.kind == PacketKind::Media && packet.track == track),
                "byte preservation must actually exercise emitted {track:?} media"
            );
        }
        // Build a multiset of ingested media payloads.
        let mut ingested: Vec<Vec<u8>> = ingest
            .iter()
            .filter(|u| u.kind == PacketKind::Media)
            .map(|u| u.payload.clone())
            .collect();
        for p in out.iter().filter(|p| p.kind == PacketKind::Media) {
            let pos = ingested
                .iter()
                .position(|b| b == &p.payload)
                .expect("every emitted payload must be a byte-identical ingested one");
            ingested.remove(pos);
        }
    }

    #[test]
    fn stats_emitted_counts_media_only_and_climbs() {
        // Observability: `Stats.emitted` must be a real running count of media output, not
        // a constant `0`. Headers/metadata must not inflate it.
        let mut e = RelayEngine::new(&cfg(2, 60));
        for u in stream(6, 32) {
            e.ingest(u);
        }
        assert_eq!(
            e.stats().emitted,
            0,
            "nothing emitted before the first poll"
        );
        let out = drain(&mut e, 20_000, 15);
        let media = out.iter().filter(|p| p.kind == PacketKind::Media).count() as u64;
        assert!(media > 0, "test must actually emit media");
        assert_eq!(
            e.stats().emitted,
            media,
            "Stats.emitted must equal the media packets emitted (headers excluded)"
        );
    }

    #[test]
    fn pacing_does_not_burst_ahead_of_wall_clock() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in stream(20, 20) {
            e.ingest(u);
        }
        // Poll once at t=0: only the first packet(s) up to the anchor should emit, not
        // the whole 40 s stream.
        let first = e.poll(0);
        let media = first.iter().filter(|p| p.kind == PacketKind::Media).count();
        assert!(media <= 2, "must not burst-flush the buffer (got {media})");
    }

    #[test]
    fn add_delay_replays_and_stays_monotonic() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in stream(12, 24) {
            e.ingest(u);
        }
        // Run live for a bit.
        let mut out = drain(&mut e, 6_000, 20);
        let resends_before = e.stats().header_resends;
        // Add 6 s of delay mid-stream.
        e.set_delay_ms(6_000);
        out.extend(drain(&mut e, 24_000, 20));
        assert_monotonic(&out);
        assert!(
            e.stats().header_resends > resends_before,
            "a splice must re-send seq headers"
        );
        assert!(e.stats().splices >= 2);
    }

    #[test]
    fn splice_snaps_audio_to_the_frame_before_the_idr() {
        // At every splice the audio start is the AAC frame nearest-but-NOT-after the
        // IDR, so the per-splice residual (IDR_dts − audio_dts) is non-negative and under
        // one AAC frame - audio never begins after the video, and lip-sync drift stays
        // bounded across many splices.
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in stream(16, 24) {
            e.ingest(u);
        }
        let mut out = drain(&mut e, 6_000, 20);
        e.set_delay_ms(6_000);
        out.extend(drain(&mut e, 30_000, 20));
        assert_monotonic(&out);

        let splices = e.stats().splices;
        assert!(
            splices >= 2,
            "expected at least two splices (got {splices})"
        );
        let residual = e.stats().residual_ms;
        assert!(
            residual >= 0,
            "audio must never start after the IDR (residual {residual} < 0)"
        );
        // Each splice contributes < one AAC frame of residual.
        assert!(
            residual <= splices as i64 * AFRAME_MS,
            "residual {residual} must stay under one AAC frame per splice ({splices})"
        );
    }

    #[test]
    fn splice_floor_drops_stale_pre_idr_video() {
        // Video arrives about 100 ms after the audio sampled with it (encoder lookahead), so
        // the AAC frame nearest-but-not-after a splice IDR sits in the buffer ahead of the
        // last old-GOP video frames. Snapping audio back to it puts those stale frames between
        // the cursor and the IDR; they must be dropped, not emitted into the new timeline
        // after the header resend. IDRs carry one extra byte so the output can name them.
        const VIDEO_LAG_MS: i64 = 100;
        let mut media: Vec<Ingest> = (0..16).flat_map(|g| gop_media(g, 24)).collect();
        for u in media.iter_mut().filter(|u| u.is_idr) {
            u.payload.push(0);
        }
        let lag = |track| {
            if track == Track::Video {
                VIDEO_LAG_MS
            } else {
                0
            }
        };
        media.sort_by_key(|u| u.dts + lag(u.track));
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in headers().into_iter().chain(media) {
            e.ingest(u);
        }
        let mut out = drain(&mut e, 6_000, 20);
        e.set_delay_ms(4_000);
        out.extend(drain(&mut e, 30_000, 20));
        assert_monotonic(&out);
        assert!(e.stats().splices >= 2);
        let mut awaiting_idr = false;
        for p in &out {
            match (p.kind, p.track) {
                (PacketKind::VideoSeqHeader, _) => awaiting_idr = true,
                (PacketKind::Media, Track::Video) if awaiting_idr => {
                    assert_eq!(
                        p.payload.len(),
                        25,
                        "stale pre-IDR video was emitted after a splice at out DTS {}",
                        p.dts
                    );
                    awaiting_idr = false;
                }
                _ => {}
            }
        }
        assert_eq!(e.stats().monotonic_corrections, 0);
    }

    #[test]
    fn remove_delay_hard_cuts_forward_monotonic() {
        let mut e = RelayEngine::new(&cfg(8, 60));
        for u in stream(16, 24) {
            e.ingest(u);
        }
        let mut out = drain(&mut e, 6_000, 20);
        // Remove delay → hard-cut to live.
        let splices = e.stats().splices;
        e.set_delay_ms(0);
        out.extend(drain(&mut e, 6_400, 20));
        assert_eq!(
            e.stats().splices,
            splices,
            "the delayed picture keeps playing"
        );
        let head = e.buffer.head_dts();
        let next_idr = stream(2, 24).into_iter().find(|u| u.is_idr).unwrap();
        e.ingest(Ingest {
            dts: head + 80,
            ..next_idr
        });
        out.extend(drain(&mut e, 40_000, 20));
        assert_eq!(e.stats().splices, splices + 1);
        assert_monotonic(&out);
        // After removing, the tail approaches the live edge (delay shrinks toward 0).
        assert!(
            e.stats().current_delay_ms <= 2_000,
            "removed delay should be ~live"
        );
    }

    /// Eviction under an active delay, proven through the *engine's* splice+resend
    /// wiring — not just the RingBuffer's `forced_cut_to_dts` signal, which `buffer.rs`
    /// already covers in isolation. A reader parked behind a delay while the writer
    /// races ahead at a bitrate the ring cannot hold at that depth must be force-cut:
    /// the engine counts the forced cut, arms a splice, re-sends SPS/PPS+ASC, keeps
    /// out-DTS strictly monotonic through the discontinuity, and keeps the applied delay
    /// *bounded by the ring* (content is dropped) instead of letting it grow unbounded.
    #[test]
    fn eviction_under_active_delay_forces_a_monotonic_cut_through_the_engine() {
        // A 9.6 MB ring, far below the production budget, so a few high-bitrate GOPs
        // overrun it at a 4 s delay.
        let cfg = cfg(0, 4);
        let cap = 9_600_000;
        let mut e = RelayEngine::new(&cfg);
        e.buffer = RingBuffer::new(cap);

        // Prime ~4 s of low-bitrate history and start at the live edge.
        for u in stream(2, 100) {
            e.ingest(u);
        }
        let _ = e.poll(0); // auto-start at the default (0 s) delay
                           // Park the reader at the oldest IDR by asking for the full 4 s of delay — the
                           // whole primed history — then do NOT poll again until the writer has raced
                           // ahead, so the reader stays pinned there (a stalled/slow egress under a delay).
        e.set_delay_ms(4_000);
        let _ = e.poll(1); // resolve that seek's splice so it is not what we measure next
        let resends_before = e.stats().header_resends;
        assert_eq!(
            e.stats().forced_cuts,
            0,
            "no forced cut before the writer overruns the parked reader"
        );
        assert!(
            e.stats().current_delay_ms >= 3_500,
            "the reader should be parked ~4 s behind, got {} ms",
            e.stats().current_delay_ms
        );

        // The writer now races ahead at a bitrate the 9.6 MB ring cannot hold at 4 s of
        // depth: six ~4.2 MB GOPs continuing the same DTS timeline. We never poll during
        // the feed, so eviction must overrun the pinned reader.
        for g in 2..8i64 {
            for u in gop_media(g, 50_000) {
                e.ingest(u);
            }
        }

        // The forced cut is recorded during ingest, off an evicted GOP…
        let after_feed = e.stats();
        assert!(
            after_feed.forced_cuts >= 1,
            "eviction overrunning the parked reader must force a hard-cut (got {})",
            after_feed.forced_cuts
        );
        assert!(
            after_feed.evicted_gops >= 1,
            "the overrun must actually evict GOPs (got {})",
            after_feed.evicted_gops
        );
        assert!(
            after_feed.buffered_bytes <= cap,
            "the ring must stay within capacity ({} > {cap})",
            after_feed.buffered_bytes
        );
        // …and the forced cut kept the applied delay bounded near the target instead of
        // growing to the ~12 s of history a still-pinned reader would imply.
        assert!(
            after_feed.current_delay_ms <= 5_000,
            "the forced cut must keep the delay bounded near the 4 s target, got {} ms",
            after_feed.current_delay_ms
        );

        // Draining resolves the armed splice: re-send headers and keep DTS strictly
        // monotonic per track through the forced cut.
        let out = drain(&mut e, 40_000, 20);
        assert_monotonic(&out);
        assert!(
            e.stats().header_resends > resends_before,
            "the forced cut must re-send SPS/PPS+ASC (resends {} !> {resends_before})",
            e.stats().header_resends
        );
    }

    #[test]
    fn ten_megabit_stream_reaches_midstream_two_minute_delay_without_forced_cuts() {
        let mut e = RelayEngine::new(&cfg(0, 120));
        for header in headers() {
            e.ingest(header);
        }
        e.set_delay_ms(5_000);
        let (mut video, mut audio) = (0i64, 0i64);
        let mut requested = false;
        let mut reached = None;
        let mut last = [None, None];
        loop {
            let vtime = video * 1000 / 30;
            let atime = audio * 1024 * 1000 / 48_000;
            let now = vtime.min(atime);
            if now > 180_000 {
                break;
            }
            if now >= 20_000 && !requested {
                e.set_delay_ms(120_000);
                requested = true;
            }
            let (track, is_idr, size) = if vtime <= atime {
                let idr = video % 60 == 0;
                video += 1;
                (Track::Video, idr, 10_000_000 / 8 / 30)
            } else {
                audio += 1;
                (Track::Audio, false, 427)
            };
            e.ingest(Ingest {
                track,
                kind: PacketKind::Media,
                dts: now,
                cts: 0,
                is_idr,
                payload: vec![1; size],
            });
            for p in e.poll(now) {
                if p.kind != PacketKind::Media {
                    continue;
                }
                let i = if p.track == Track::Video { 0 } else { 1 };
                assert!(last[i].is_none_or(|old| p.dts >= old));
                last[i] = Some(p.dts);
            }
            if requested && e.stats().current_delay_ms >= 118_000 {
                reached.get_or_insert(now);
            }
        }
        assert!(
            reached.is_some_and(|time| time <= 145_000),
            "target never reached: {:?}",
            e.stats()
        );
        assert_eq!(e.stats().forced_cuts, 0);
        assert_eq!(e.stats().achievable_max_delay_ms, 120_000);
        assert!(
            e.stats().buffered_bytes < 180_000_000,
            "DTS age must bound normal occupancy"
        );
    }

    #[test]
    fn hard_byte_ceiling_reduces_an_unreachable_target_before_it_stalls() {
        let mut e = RelayEngine::new(&cfg(0, 120));
        e.buffer = RingBuffer::new(1_000_000);
        for g in 0..40 {
            let mut media = gop_media(g, 1000);
            // This is a live clock test, not a preloaded-file fixture: do not move
            // time back to the GOP's start when its audio arrives after all video.
            media.sort_by_key(|unit| unit.dts);
            for u in media {
                let now = u.dts;
                if g == 3 {
                    e.set_delay_ms(120_000);
                }
                e.ingest(u);
                let _ = e.poll(now);
            }
        }
        assert!(e.target_delay_ms() < 120_000);
        assert!(e.stats().current_delay_ms >= e.target_delay_ms() - 2_000);
        assert!(e.stats().buffered_bytes <= 1_000_000);
        assert_eq!(e.stats().forced_cuts, 0);
    }

    /// A bitrate too high for the chosen delay lowers it for the rest of that broadcast only:
    /// it must not rise again by itself (viewers would see a replay), and the next broadcast
    /// must start from what the user chose, not from the lowered value.
    #[test]
    fn a_delay_lowered_by_the_bitrate_stays_lowered_until_the_next_broadcast() {
        let mut e = RelayEngine::new(&cfg(0, 120));
        e.buffer = RingBuffer::new(1_000_000);
        e.set_delay_ms(120_000);
        let mut targets = Vec::new();
        // Forty heavy GOPs, then forty at a tenth of the bitrate, which leaves ample room.
        for g in 0..80 {
            let mut media = gop_media(g, if g < 40 { 1000 } else { 100 });
            media.sort_by_key(|unit| unit.dts);
            for u in media {
                let now = u.dts;
                e.ingest(u);
                let _ = e.poll(now);
                if targets.last() != Some(&e.target_delay_ms()) {
                    targets.push(e.target_delay_ms());
                }
            }
        }
        assert!(e.output_started());
        assert!(*targets.last().unwrap() < 120_000, "{targets:?}");
        assert!(
            targets.windows(2).all(|pair| pair[1] < pair[0]),
            "the delay may only ever go down by itself: {targets:?}"
        );
        assert!(e.achievable_max_delay_ms() > e.target_delay_ms());

        e.reset_input();
        assert_eq!(e.target_delay_ms(), 120_000, "the next broadcast");
        // A delay the user sets is what the next broadcast starts from, whatever came before.
        e.set_delay_ms(30_000);
        e.reset_input();
        assert_eq!(e.target_delay_ms(), 30_000);
    }

    /// Destinations connect only once the opening delay is nearly held, and `poll` runs only
    /// once they are connected. A bitrate too high to ever hold the chosen delay must
    /// therefore lower it while recording, or nothing airs until OBS stops.
    #[test]
    fn a_bitrate_too_high_for_the_opening_delay_still_starts_the_broadcast() {
        let hold_after = |payload: usize| {
            let mut e = RelayEngine::new(&cfg(0, 120));
            e.buffer = RingBuffer::new(1_000_000);
            e.set_delay_ms(120_000);
            let mut lowered_early = false;
            for g in 0..40 {
                let mut media = gop_media(g, payload);
                media.sort_by_key(|unit| unit.dts);
                for u in media {
                    e.ingest(u);
                    lowered_early |= e.target_delay_ms() < 120_000
                        && e.buffer.buffered_bytes() < e.buffer.capacity_bytes() / 2;
                }
            }
            assert!(!lowered_early, "a short burst must not lower the delay");
            (e.hold_remaining_ms(), e.target_delay_ms())
        };
        let (hold, target) = hold_after(1000);
        assert_eq!(hold, 0, "output can start");
        assert!(target > 0 && target < 120_000, "{target}");
        // With room for the whole delay, the opening hold is the delay the user chose.
        let (hold, target) = hold_after(50);
        assert_eq!(target, 120_000);
        assert!(hold > 0);
    }

    #[test]
    #[ignore = "Full-sized two-ring memory/retention measurement; explicit performance run"]
    fn measure_full_sized_two_input_retention() {
        let mut engines = [
            RelayEngine::new(&cfg(180, 180)),
            RelayEngine::new(&cfg(180, 180)),
        ];
        for engine in &mut engines {
            for header in headers() {
                engine.ingest(header);
            }
        }
        let mut retained = Vec::new();
        let mut peak = 0;
        println!(
            "RING_PROFILE pid={} simulated_seconds=600 video_kbps=6000 audio_kbps=160 inputs=2",
            std::process::id()
        );
        for g in 0..300 {
            let mut units = gop_media(g, 24590);
            for unit in &mut units {
                if unit.track == Track::Audio {
                    unit.payload.resize(427, 0);
                }
            }
            units.sort_by_key(|u| u.dts);
            for unit in units {
                let now = unit.dts;
                engines[0].ingest(unit.clone());
                engines[1].ingest(unit);
                for engine in &mut engines {
                    drop(engine.poll(now));
                }
            }
            let bytes: u64 = engines.iter().map(|e| e.stats().buffered_bytes).sum();
            peak = peak.max(bytes);
            assert!(bytes <= 2 * crate::config::MAX_RING_BYTES);
            if [89, 119, 179, 299].contains(&g) {
                println!(
                    "RING_SAMPLE simulated_s={} retained_bytes={bytes}",
                    (g + 1) * 2
                );
                retained.push(bytes);
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        assert!(
            retained.last().unwrap().abs_diff(retained[1]) < 7_000_000,
            "retention must plateau after the configured window, not grow with session length"
        );
        assert!(
            engines
                .iter()
                .all(|e| e.stats().forced_cuts == 0 && e.stats().current_delay_ms >= 178_000),
            "full 180-second playback must fit both rings without forced cuts"
        );
        println!(
            "RING_RESULT peak_retained_bytes={peak} combined_hard_cap_bytes={} forced_cuts=0",
            2 * crate::config::MAX_RING_BYTES
        );
    }

    #[test]
    fn two_independent_rings_remain_bounded_when_one_output_stalls() {
        let mut engines = [
            RelayEngine::new(&cfg(0, 180)),
            RelayEngine::new(&cfg(0, 180)),
        ];
        // Scale down the same byte-ceiling mechanism to exercise repeated eviction cheaply.
        for engine in &mut engines {
            engine.buffer = RingBuffer::new(1_000_000);
        }
        let mut healthy_sent = 0;
        for g in 0..100 {
            let mut units = gop_media(g, 1500);
            units.sort_by_key(|u| u.dts);
            for unit in units {
                let now = unit.dts;
                engines[0].ingest(unit.clone());
                engines[1].ingest(unit);
                healthy_sent += engines[0].poll(now).len();
                let sum: u64 = engines.iter().map(|e| e.stats().buffered_bytes).sum();
                assert!(sum <= 2_000_000);
            }
        }
        assert!(
            healthy_sent > 1000,
            "the healthy reader must continue while its peer never polls"
        );
        assert!(engines.iter().all(|e| e.stats().evicted_gops > 0));
        assert_eq!(crate::config::MAX_RING_BYTES * 2, 512 * 1024 * 1024);
    }

    #[test]
    fn sorted_gop_ordered_and_audio_lagged_mux_sustain_one_times_output() {
        for mode in 0..3 {
            let mut e = RelayEngine::new(&cfg(0, 120));
            for h in headers() {
                e.ingest(h);
            }
            let mut media: Vec<_> = (0..30).flat_map(|g| gop_media(g, 100)).collect();
            if mode != 1 {
                media.sort_by_key(|u| {
                    u.dts
                        + if mode == 2 && u.track == Track::Audio {
                            250
                        } else {
                            0
                        }
                });
            }
            let mut now = 0;
            let mut output = Vec::new();
            for mut u in media {
                if u.track == Track::Video {
                    u.cts = 66;
                }
                let arrival = u.dts
                    + if mode == 2 && u.track == Track::Audio {
                        250
                    } else {
                        0
                    };
                // Mux order can invert DTS; the monotonic clock never goes backwards.
                while now < arrival {
                    output.extend(e.poll(now));
                    now += 1;
                }
                e.ingest(u);
                output.extend(e.poll(now));
            }
            while now <= 60_250 {
                output.extend(e.poll(now));
                now += 1;
            }
            assert_monotonic(&output);
            let video: Vec<_> = output
                .iter()
                .filter(|p| p.kind == PacketKind::Media && p.track == Track::Video)
                .collect();
            assert!(video.iter().all(|p| p.pts - p.dts == 66));
            let high = video.last().unwrap().dts;
            assert!((high - 60_000i64).abs() <= VFRAME_MS, "mode {mode}: {high}");
            assert_eq!(e.stats().forced_cuts, 0);
        }
    }

    #[test]
    fn an_empty_reconnect_does_not_pin_evicted_epoch_headers() {
        let mut e = RelayEngine::new(&cfg(0, 4));
        e.ingest(Ingest {
            track: Track::Video,
            kind: PacketKind::Media,
            dts: 0,
            cts: 0,
            is_idr: true,
            payload: vec![0],
        });
        e.poll(0);
        e.continue_input(100);
        for epoch in 0..100 {
            e.continue_input(2000);
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::Metadata,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: vec![epoch],
            });
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::VideoSeqHeader,
                dts: 0,
                cts: 0,
                is_idr: false,
                payload: vec![epoch; 1024],
            });
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts: 0,
                cts: 0,
                is_idr: true,
                payload: vec![epoch],
            });
        }
        assert!(
            e.epochs.len() <= 8,
            "headers must follow the retained media window"
        );
        e.set_delay_ms(4000);
        let out = e.poll(200000);
        assert!(
            out.iter()
                .any(|packet| packet.kind == PacketKind::VideoSeqHeader && packet.payload[0] == 97),
            "replaying a retained older epoch must still send that epoch's headers"
        );
        assert!(
            out.iter()
                .any(|p| p.kind == PacketKind::Metadata && p.payload == [97]),
            "replay must send the buffered epoch's metadata, never the newest input's metadata"
        );
    }

    #[test]
    fn a_pump_pause_does_not_release_seconds_of_media_in_one_poll() {
        let mut e = RelayEngine::new(&cfg(0, 120));
        for dts in (0..=3000).step_by(20) {
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts,
                cts: 17,
                is_idr: dts % 2000 == 0,
                payload: vec![1],
            });
            if dts == 0 {
                e.poll(0);
            }
        }
        let media =
            |out: Vec<OutPacket>| out.iter().filter(|p| p.kind == PacketKind::Media).count();
        let burst = media(e.poll(3000));
        assert!(
            (1..=4).contains(&burst),
            "a 3 s pause released {burst} frames in one poll"
        );
        // The backlog is then repaid at no more than 1.25x: 50 frames of 20 ms per second at
        // 1x, at most 62 or 63 per second while catching up.
        let repaid: usize = (3001..=4000).map(|now| media(e.poll(now))).sum();
        assert!((55..=63).contains(&repaid), "repaid {repaid} frames in 1 s");
        assert_eq!(
            e.stats().timing_resets,
            0,
            "a 3 s pause is caught up, not reset"
        );
    }

    /// Feed a real-time publisher while the pump polls every 5 ms except during each
    /// `(start, length)` stall. Returns the engine and the largest viewer delay (send time
    /// minus capture time) seen in the final 10 s.
    fn run_with_pump_stalls(
        delay_ms: i64,
        until: i64,
        stalls: &[(i64, i64)],
    ) -> (RelayEngine, i64) {
        let mut e = RelayEngine::new(&cfg(0, 60));
        e.set_delay_ms(delay_ms);
        let mut obs = LivePublisher::new(b'A', 0);
        for h in obs.headers() {
            e.ingest(h);
        }
        let mut worst = 0;
        let mut now = 0;
        while now <= until {
            for u in obs.until(now) {
                e.ingest(u);
            }
            if !stalls
                .iter()
                .any(|&(at, len)| (at..at + len).contains(&now))
            {
                for p in e.poll(now) {
                    if p.kind == PacketKind::Media && now >= until - 10_000 {
                        worst = worst.max(now - origin(&p).1);
                    }
                }
            }
            now += 5;
        }
        (e, worst)
    }

    #[test]
    fn repeated_pump_stalls_do_not_add_viewer_delay() {
        // A 150 ms stall every 10 s used to add 150 ms of delay each time, for good.
        // Offset from output start (10 s at the 10 s delay), which a stall would simply defer.
        let stalls: Vec<_> = (1..=38).map(|i| (i * 10_000 + 5_000, 150)).collect();
        for delay in [0, 10_000] {
            let (_, baseline) = run_with_pump_stalls(delay, 400_000, &[]);
            let (e, worst) = run_with_pump_stalls(delay, 400_000, &stalls);
            assert!(
                (delay..=delay + 200).contains(&baseline),
                "delay {delay}: {baseline} ms without stalls"
            );
            assert!(
                worst <= baseline + 20,
                "delay {delay}: viewers were {worst} ms behind after 38 stalls, {baseline} ms without"
            );
            assert_eq!(e.stats().timing_resets, 0);
            assert_eq!(e.stats().behind_ms, 0);
        }
    }

    #[test]
    fn a_stall_under_the_catch_up_ceiling_is_repaid_in_full() {
        let (e, worst) = run_with_pump_stalls(0, 60_000, &[(20_000, 2_500)]);
        assert!(
            worst <= 50,
            "viewers still {worst} ms behind 37 s after the stall"
        );
        assert_eq!(e.stats().timing_resets, 0);
    }

    /// Viewer lag (newest emitted media, ms) sampled at `at` while a 20 ms pump runs, with a
    /// 3.5 s stall at 20 s and an optional re-set of the same delay at `reset_at`.
    fn lag_after_a_timing_reset(delay_ms: i64, at: &[i64], reset_at: Option<i64>) -> Vec<i64> {
        let mut e = RelayEngine::new(&cfg(0, 60));
        e.set_delay_ms(delay_ms);
        let mut obs = LivePublisher::new(b'A', 0);
        for h in obs.headers() {
            e.ingest(h);
        }
        let (mut now, mut lag, mut seen) = (0, 0, Vec::new());
        let end = *at.last().expect("samples");
        while now <= end {
            for u in obs.until(now) {
                e.ingest(u);
            }
            if reset_at == Some(now) {
                e.set_delay_ms(delay_ms);
            }
            if !(20_000..23_500).contains(&now) {
                for p in e.poll(now) {
                    if p.kind == PacketKind::Media {
                        lag = now - origin(&p).1;
                    }
                }
            }
            if at.contains(&now) {
                seen.push(lag);
            }
            now += 20;
        }
        assert_eq!(e.stats().timing_resets, 1);
        seen
    }

    #[test]
    fn a_timing_reset_fades_slowly_and_setting_the_delay_again_clears_it() {
        const MIN: i64 = 60_000;
        for delay in [0, 10_000] {
            // Drift correction takes the added delay back at no more than 0.2 %, and stops
            // inside its half-GOP deadband: this is what the Health copy promises.
            let lag = lag_after_a_timing_reset(delay, &[MIN, 10 * MIN, 30 * MIN, 60 * MIN], None);
            assert!(
                (delay + 3_300..=delay + 3_600).contains(&lag[0]),
                "{delay}: {lag:?}"
            );
            assert!(lag.windows(2).all(|w| w[1] < w[0]), "{delay}: {lag:?}");
            assert!(
                (delay + 1_200..=delay + 1_800).contains(&lag[2]),
                "{delay}: {lag:?}"
            );
            assert!(
                (delay + 900..=delay + 1_300).contains(&lag[3]),
                "{delay}: {lag:?}"
            );
            // Setting the delay again splices straight back to it, to keyframe precision
            // (inside the corrector's deadband, so it stays there).
            let lag = lag_after_a_timing_reset(delay, &[MIN, MIN + 10_000], Some(MIN));
            assert!(lag[1] <= delay + 1_000, "{delay}: {lag:?}");
        }
    }

    #[test]
    fn a_stall_beyond_the_catch_up_ceiling_restarts_the_schedule_once_and_reports_it() {
        let (e, worst) = run_with_pump_stalls(0, 60_000, &[(20_000, 3_500)]);
        let s = e.stats();
        assert_eq!(s.timing_resets, 1);
        assert!(
            (3_400..=3_600).contains(&s.timing_reset_ms),
            "reset {} ms",
            s.timing_reset_ms
        );
        // The stall's length stays as extra delay; the report says so.
        assert!(
            (3_400..=3_600).contains(&worst),
            "viewers {worst} ms behind"
        );
    }

    #[test]
    fn returning_to_live_finishes_at_the_next_fresh_idr() {
        let mut e = RelayEngine::new(&cfg(4, 120));
        for dts in (0..6000).step_by(20) {
            e.ingest(Ingest {
                track: Track::Video,
                kind: PacketKind::Media,
                dts,
                cts: 17,
                is_idr: dts % 2000 == 0,
                payload: vec![(dts / 1000) as u8],
            });
            e.poll(dts);
        }
        e.set_delay_ms(0);
        e.poll(5999);
        e.ingest(Ingest {
            track: Track::Video,
            kind: PacketKind::Media,
            dts: 6000,
            cts: 17,
            is_idr: true,
            payload: vec![6],
        });
        let mut out = Vec::new();
        for now in 6000..6040 {
            out.extend(e.poll(now));
        }
        let fresh = out
            .iter()
            .find(|p| p.kind == PacketKind::Media && p.payload == [6])
            .expect("fresh live IDR");
        assert_eq!(fresh.pts - fresh.dts, 17);
        assert_eq!(e.stats().current_delay_ms, 0);
    }

    #[test]
    fn reconnect_recovers_and_restarts_timeline_near_zero() {
        // A Twitch reconnect must (a) not stall, and (b) restart the output timeline
        // near 0 for the fresh session - not continue from the old large DTS.
        let mut e = RelayEngine::new(&cfg(4, 60));
        for u in stream(12, 24) {
            e.ingest(u);
        }
        let out1 = drain(&mut e, 30_000, 20);
        let max1 = out1
            .iter()
            .filter(|p| p.kind == PacketKind::Media)
            .map(|p| p.dts)
            .max()
            .unwrap_or(0);
        assert!(max1 > 3_000, "first session advanced the timeline");

        e.on_reconnect(); // simulate a Twitch reconnect

        let out2 = drain(&mut e, 30_000, 20);
        // It recovered (emitted media) rather than stalling…
        let first2 = out2
            .iter()
            .find(|p| p.kind == PacketKind::Media)
            .map(|p| p.dts)
            .expect("reconnect must not stall - it should resume emitting");
        // …restarting the new session's timeline near 0…
        assert!(
            first2 < 2_000,
            "reconnect must restart the timeline near 0 (got {first2})"
        );
        // …and re-sent the sequence headers for the new socket.
        assert!(out2.iter().any(|p| p.kind == PacketKind::VideoSeqHeader));
        assert_monotonic(&out2);
    }

    /// Regression: "Remove delay" while already live is a no-op seek. It
    /// used to report `Moved` anyway, arming a splice the cursor - sitting mid-GOP past
    /// the newest IDR - could never satisfy, so egress froze until eviction swept the
    /// cursor forward (minutes of dead air). The GUI disables the button at zero delay;
    /// the global hotkey does not, so this is reachable in production.
    #[test]
    fn removing_delay_while_already_live_keeps_egress_flowing() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in stream(8, 24) {
            e.ingest(u);
        }
        let warm = drain(&mut e, 4_000, 20);
        assert!(warm.iter().any(|p| p.kind == PacketKind::Media));

        e.set_delay_ms(0); // remove-delay hotkey, already at zero

        // At zero delay the cursor tracks the live edge, so the warm-up drains the whole
        // backlog. In production the writer never stops - model that by feeding the GOPs
        // that arrive after the remove, so a healthy engine has fresh media to emit. A
        // regression (arming a splice the mid-GOP cursor can never satisfy) would freeze
        // egress here despite the new content.
        for u in stream(16, 24)
            .into_iter()
            .filter(|u| u.kind == PacketKind::Media && u.dts >= 8 * GOP_MS)
        {
            e.ingest(u);
        }

        let after = drain(&mut e, 12_000, 20);
        assert!(
            after.iter().any(|p| p.kind == PacketKind::Media),
            "a no-op remove must not stall egress"
        );
        assert_eq!(
            e.stats().splice_resyncs,
            0,
            "no splice should have been armed, so none needs resyncing"
        );
        assert_monotonic(&after);
    }

    /// The same regression after a reconnect: at zero delay the cursor is normally
    /// mid-GOP, so `on_reconnect`'s re-seek cannot move it. The pending splice must then
    /// hard-cut forward to the next IDR the writer produces instead of stalling.
    #[test]
    fn reconnect_at_zero_delay_resyncs_to_the_next_idr() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        for u in stream(6, 24) {
            e.ingest(u);
        }
        // Emit only ~1 s so the cursor parks mid-GOP, past the newest IDR.
        assert!(drain(&mut e, 1_000, 20)
            .iter()
            .any(|p| p.kind == PacketKind::Media));

        e.on_reconnect();

        // The writer keeps recording across a socket drop: feed the following GOPs.
        for u in stream(10, 24)
            .into_iter()
            .filter(|u| u.kind == PacketKind::Media && u.dts >= 6 * GOP_MS)
        {
            e.ingest(u);
        }

        let out = drain(&mut e, 20_000, 20);
        assert!(
            out.iter().any(|p| p.kind == PacketKind::Media),
            "a zero-delay reconnect must resume, not stall mid-GOP"
        );
        assert!(
            e.stats().splice_resyncs >= 1,
            "the mid-GOP cursor had to be hard-cut forward to an IDR"
        );
        assert!(out.iter().any(|p| p.kind == PacketKind::VideoSeqHeader));
        assert_monotonic(&out);
    }

    #[test]
    fn no_output_before_a_keyframe() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        // Only headers + audio, no video IDR yet.
        for u in headers() {
            e.ingest(u);
        }
        e.ingest(Ingest {
            track: Track::Audio,
            kind: PacketKind::Media,
            dts: 0,
            cts: 0,
            is_idr: false,
            payload: vec![1, 2, 3],
        });
        assert!(
            e.poll(0).is_empty(),
            "nothing emits until an IDR is buffered"
        );
    }

    /// Feed media in "real time": the writer records a frame at DTS `d` only once the
    /// wall clock reaches `d`, so at any instant the ring holds only the history that has
    /// actually elapsed. This is what makes a large delay request start out *capped* -
    /// the plain `stream(); ingest all; drain()` pattern buffers everything up front and
    /// can never exercise the sticky-target ramp.
    fn media_of(units: &[Ingest]) -> Vec<Ingest> {
        units
            .iter()
            .filter(|u| u.kind == PacketKind::Media)
            .cloned()
            .collect()
    }

    #[test]
    fn sticky_target_completes_a_capped_delay_once_the_ring_fills() {
        // Ask for 20 s of delay after only ~4 s has been recorded. The initial seek can
        // only reach the oldest IDR (a partial delay); the engine must keep the target
        // armed and, the moment the ring holds >=20 s, jump straight to the full 20 s -
        // no second `set_delay_ms`, exactly one extra splice.
        let mut e = RelayEngine::new(&cfg(0, 90));
        let all = stream(40, 24);
        for h in all.iter().filter(|u| u.kind != PacketKind::Media) {
            e.ingest(h.clone());
        }
        let media = media_of(&all);

        let step = 20;
        let mut fed = vec![false; media.len()];
        let mut out = Vec::new();
        let mut requested = false;
        let mut capped_seen = false;
        let mut now = 0;
        while now <= 60_000 {
            for (i, u) in media.iter().enumerate() {
                if !fed[i] && u.dts <= now {
                    e.ingest(u.clone());
                    fed[i] = true;
                }
            }
            if !requested && now >= 4_000 {
                e.set_delay_ms(20_000);
                requested = true;
            }
            out.extend(e.poll(now));
            // Shortly after the request only a few seconds of history exist, so the
            // applied delay is still far below the 20 s asked for - proving there is a
            // real gap for the ramp to close later.
            if requested && !capped_seen && now <= 8_000 {
                assert!(
                    e.stats().current_delay_ms < 12_000,
                    "delay should start capped at buffered history, got {}",
                    e.stats().current_delay_ms
                );
                capped_seen = true;
            }
            now += step;
        }

        assert!(capped_seen, "the capped phase was never observed");
        assert_monotonic(&out);
        let delay = e.stats().current_delay_ms;
        assert!(
            (18_000..=22_000).contains(&delay),
            "sticky target must reach ~20 s once the ring has buffered it, got {delay}"
        );
    }

    /// A real-time publisher for one input epoch: each media payload carries the epoch tag
    /// and its capture time (wall ms), so a test can measure the delay viewers get and
    /// detect replayed or reordered content from the output alone.
    struct LivePublisher {
        tag: u8,
        /// Wall time at which this epoch's source DTS 0 was captured.
        wall_base: i64,
        next_video: i64,
        next_audio: i64,
        /// Send OBS's Twitch VOD Track too, after or before the stream's own audio frame.
        vod: Option<VodOrder>,
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum VodOrder {
        AfterAudio,
        BeforeAudio,
    }

    impl LivePublisher {
        fn new(tag: u8, wall_base: i64) -> Self {
            Self::with_vod(tag, wall_base, None)
        }

        fn with_vod(tag: u8, wall_base: i64, vod: Option<VodOrder>) -> Self {
            LivePublisher {
                tag,
                wall_base,
                next_video: 0,
                next_audio: 0,
                vod,
            }
        }

        fn headers(&self) -> Vec<Ingest> {
            let mut h = headers();
            if self.vod.is_some() {
                h.push(Ingest {
                    track: Track::VodAudio,
                    payload: b"VOD".to_vec(),
                    ..h[2].clone()
                });
            }
            for u in &mut h {
                u.payload.push(self.tag);
            }
            h
        }

        /// Everything captured up to wall time `now`, in capture order.
        fn until(&mut self, now: i64) -> Vec<Ingest> {
            let mut out = Vec::new();
            loop {
                let (v, a) = (self.next_video, self.next_audio);
                let t = v.min(a);
                if self.wall_base + t > now {
                    break;
                }
                let track = if v <= a { Track::Video } else { Track::Audio };
                let mut payload = vec![self.tag];
                payload.extend_from_slice(&(self.wall_base + t).to_le_bytes());
                out.push(Ingest {
                    track,
                    kind: PacketKind::Media,
                    dts: t,
                    cts: 0,
                    is_idr: track == Track::Video && (t / VFRAME_MS) % (GOP_MS / VFRAME_MS) == 0,
                    payload,
                });
                if track == Track::Video {
                    self.next_video += VFRAME_MS;
                    continue;
                }
                self.next_audio += AFRAME_MS;
                if let Some(order) = self.vod {
                    let vod = Ingest {
                        track: Track::VodAudio,
                        ..out[out.len() - 1].clone()
                    };
                    let at = out.len() - usize::from(order == VodOrder::BeforeAudio);
                    out.insert(at, vod);
                }
            }
            out
        }
    }

    /// `(epoch tag, capture wall ms)` of an emitted media packet built by [`LivePublisher`].
    fn origin(p: &OutPacket) -> (u8, i64) {
        let mut ms = [0u8; 8];
        ms.copy_from_slice(&p.payload[1..9]);
        (p.payload[0], i64::from_le_bytes(ms))
    }

    /// One broadcast through every way the output can jump: delay added, removed, added,
    /// lowered, an OBS restart, and every destination reconnecting. Returns the output before
    /// and after that reconnect, which starts a new output timeline.
    fn eventful_broadcast(
        vod: Option<VodOrder>,
        vod_after_restart: Option<VodOrder>,
    ) -> ([Vec<OutPacket>; 2], RelayEngine) {
        let mut e = RelayEngine::new(&cfg(0, 60));
        let mut obs = LivePublisher::with_vod(b'A', 0, vod);
        for h in obs.headers() {
            e.ingest(h);
        }
        let mut out = [Vec::new(), Vec::new()];
        for now in (0..=140_000).step_by(20) {
            match now {
                20_000 => e.set_delay_ms(10_000),
                40_000 => e.set_delay_ms(0),
                50_000 => e.set_delay_ms(8_000),
                60_000 => e.set_delay_ms(4_000),
                70_000 => e.end_input(),
                73_000 => {
                    e.continue_input(3_000);
                    obs = LivePublisher::with_vod(b'B', now, vod_after_restart);
                    for h in obs.headers() {
                        e.ingest(h);
                    }
                }
                110_000 => e.on_reconnect(),
                _ => {}
            }
            if !(70_000..73_000).contains(&now) {
                for u in obs.until(now) {
                    e.ingest(u);
                }
            }
            out[usize::from(now >= 110_000)].extend(e.poll(now));
        }
        (out, e)
    }

    /// OBS's Twitch VOD Track must be delayed exactly like the stream it belongs to, and its
    /// presence must not move a single video or audio frame of that stream.
    #[test]
    fn the_vod_track_follows_the_stream_audio_and_never_changes_the_stream() {
        let (without, plain) = eventful_broadcast(None, None);
        assert!(plain.stats().splices >= 5);
        for order in [VodOrder::AfterAudio, VodOrder::BeforeAudio] {
            let (with, e) = eventful_broadcast(Some(order), Some(order));
            assert_eq!(e.stats().monotonic_corrections, 0);
            assert_eq!(e.stats().splices, plain.stats().splices);
            for (with, without) in with.iter().zip(&without) {
                assert_monotonic(with);
                let stream: Vec<_> = with.iter().filter(|p| p.track != Track::VodAudio).collect();
                assert!(
                    stream.iter().copied().eq(without),
                    "the stream itself changed when the VOD track was added ({order:?})"
                );
                let frames = |track| {
                    with.iter()
                        .filter(|p| p.track == track && p.kind == PacketKind::Media)
                        .map(|p| (origin(p), p.dts))
                        .collect::<Vec<_>>()
                };
                let (audio, vod) = (frames(Track::Audio), frames(Track::VodAudio));
                if order == VodOrder::AfterAudio {
                    assert_eq!(vod, audio, "the VOD track left the stream's timeline");
                } else {
                    // Snapping lands on the stream's own frame, just past the VOD track's.
                    assert!(vod.iter().all(|frame| audio.contains(frame)));
                    assert!(vod.len() as u64 + e.stats().splices >= audio.len() as u64);
                }
                // Each resend carries both headers, from the same OBS publish as the video's.
                let mut video_tag = None;
                for p in with {
                    match (p.kind, p.track) {
                        (PacketKind::VideoSeqHeader, _) => video_tag = p.payload.last().copied(),
                        (PacketKind::AudioSeqHeader, Track::VodAudio) => {
                            assert!(p.payload.starts_with(b"VOD"));
                            assert_eq!(p.payload.last().copied(), video_tag);
                        }
                        _ => {}
                    }
                }
                let headers = |track| {
                    with.iter()
                        .filter(|p| p.kind == PacketKind::AudioSeqHeader && p.track == track)
                        .count()
                };
                assert_eq!(headers(Track::VodAudio), headers(Track::Audio));
            }
        }
    }

    /// Turning the VOD track off and restarting OBS must not leave its old header behind.
    #[test]
    fn an_obs_restart_without_the_vod_track_ends_it() {
        let (out, e) = eventful_broadcast(Some(VodOrder::AfterAudio), None);
        assert_eq!(e.stats().monotonic_corrections, 0);
        assert!(out[0].iter().any(|p| p.track == Track::VodAudio));
        let restarted = out[0]
            .iter()
            .position(|p| p.kind == PacketKind::VideoSeqHeader && p.payload.ends_with(b"B"))
            .unwrap();
        assert!(out[0][restarted..]
            .iter()
            .chain(&out[1])
            .all(|p| p.track != Track::VodAudio));
    }

    /// The user-reported defect: a stream started with 30 s selected went out live for its
    /// first 30 s and then replayed them. With a delay requested before output starts,
    /// nothing may leave until the whole delay is buffered, every packet must be at least
    /// that old when it leaves, and the source must never jump backward.
    #[test]
    fn a_stream_started_with_a_delay_is_never_sent_early_or_replayed() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        e.set_delay_ms(30_000);
        let mut obs = LivePublisher::new(b'A', 0);
        for h in obs.headers() {
            e.ingest(h);
        }
        let mut last_capture = [i64::MIN, i64::MIN];
        let mut first_media_at = None;
        let mut now = 0;
        while now <= 50_000 {
            for u in obs.until(now) {
                e.ingest(u);
            }
            if now < 29_000 {
                assert!(e.hold_remaining_ms() > 0, "still holding at {now} ms");
                assert_eq!(e.stats().current_delay_ms, 0);
            }
            for p in e.poll(now) {
                if p.kind != PacketKind::Media {
                    continue;
                }
                first_media_at.get_or_insert(now);
                let (_, captured) = origin(&p);
                assert!(
                    now - captured >= 30_000 - 50,
                    "packet captured at {captured} ms left at {now} ms, before the 30 s delay"
                );
                let i = (p.track == Track::Audio) as usize;
                assert!(captured > last_capture[i], "content replayed at {now} ms");
                last_capture[i] = captured;
            }
            now += 20;
        }
        let started = first_media_at.expect("output never started");
        assert!(
            (30_000..=33_000).contains(&started),
            "output should start once 30 s is buffered, started at {started} ms"
        );
        assert!(e.stats().output_started);
        let delay = e.stats().current_delay_ms;
        assert!((29_000..=32_500).contains(&delay), "delay {delay}");
    }

    /// OBS stopping and publishing again while a delayed tail is still draining must not
    /// lose, reorder or replay anything: the old tail drains under its own headers, then
    /// the new publish continues at the same delay under its own headers.
    #[test]
    fn a_new_publish_during_the_drain_continues_after_the_old_tail() {
        let mut e = RelayEngine::new(&cfg(0, 60));
        e.set_delay_ms(10_000);
        let mut a = LivePublisher::new(b'A', 0);
        for h in a.headers() {
            e.ingest(h);
        }
        let mut out = Vec::new();
        let mut now = 0;
        let mut b: Option<LivePublisher> = None;
        let mut last_a_captured = 0;
        while now <= 60_000 {
            if now < 25_000 {
                for u in a.until(now) {
                    last_a_captured = origin_of_ingest(&u);
                    e.ingest(u);
                }
            } else if now == 25_000 {
                e.end_input();
            } else if now == 28_000 {
                // OBS back after a 3 s outage; its timestamps restart at 0.
                e.continue_input(3_000);
                let publisher = LivePublisher::new(b'B', now);
                for h in publisher.headers() {
                    e.ingest(h);
                }
                b = Some(publisher);
            }
            if let Some(p) = b.as_mut() {
                for u in p.until(now) {
                    e.ingest(u);
                }
            }
            for p in e.poll(now) {
                out.push((now, p));
            }
            now += 20;
        }

        let media: Vec<_> = out
            .iter()
            .filter(|(_, p)| p.kind == PacketKind::Media)
            .collect();
        assert_monotonic(&out.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>());
        let first_b = media
            .iter()
            .position(|(_, p)| origin(p).0 == b'B')
            .unwrap_or_else(|| {
                panic!(
                    "the new publish never reached viewers: {:?} last={:?}",
                    e.stats(),
                    media.last().map(|(t, p)| (t, origin(p)))
                )
            });
        assert!(
            media[first_b..].iter().all(|(_, p)| origin(p).0 == b'B'),
            "old media was sent after the new publish started"
        );
        let last_a = media[..first_b]
            .iter()
            .map(|(_, p)| origin(p).1)
            .max()
            .unwrap();
        assert!(
            last_a >= last_a_captured - GOP_MS,
            "the old tail was cut: last sent {last_a} ms of {last_a_captured} ms captured"
        );
        let mut last = [i64::MIN, i64::MIN];
        for (at, p) in &media {
            let (_, captured) = origin(p);
            assert!(*at - captured >= 10_000 - 50, "sent early at {at} ms");
            let i = (p.track == Track::Audio) as usize;
            assert!(
                captured > last[i],
                "content replayed at {at} ms: {:?} {:?} after {}",
                origin(p),
                p.track,
                last[i]
            );
            last[i] = captured;
        }
        // The new epoch opens on its own keyframe, preceded by its own headers.
        let b_at = out
            .iter()
            .position(|(_, p)| p.kind == PacketKind::Media && origin(p).0 == b'B')
            .unwrap();
        let header = out[..b_at]
            .iter()
            .rev()
            .find(|(_, p)| p.kind == PacketKind::VideoSeqHeader)
            .expect("no header resend before the new epoch");
        assert_eq!(header.1.payload.last(), Some(&b'B'));
        let (at, first) = &out[b_at];
        assert_eq!(
            first.track,
            Track::Video,
            "the new epoch must open on its keyframe"
        );
        assert!(*at - origin(first).1 < 10_000 + GOP_MS + 100);
    }

    /// Runs a delayed broadcast, stops OBS at 30 s, changes the delay `changed_after` ms later
    /// and has OBS back at `back_after` ms. Returns `(sent at, packet)` media and the engine.
    fn outage(
        delay_ms: i64,
        change: (i64, i64),
        back_after: Option<i64>,
        until: i64,
    ) -> (Vec<(i64, OutPacket)>, RelayEngine) {
        const STOP: i64 = 30_000;
        let (changed_after, new_delay_ms) = change;
        let mut e = RelayEngine::new(&cfg(0, 60));
        e.set_delay_ms(delay_ms);
        let mut obs = LivePublisher::new(b'A', 0);
        for h in obs.headers() {
            e.ingest(h);
        }
        let mut out = Vec::new();
        for now in (0..=until).step_by(20) {
            if now == STOP {
                e.end_input();
            }
            if back_after.is_some_and(|back| now == STOP + back) {
                e.continue_input(now - STOP);
                obs = LivePublisher::new(b'B', now);
                for h in obs.headers() {
                    e.ingest(h);
                }
            }
            if now == STOP + changed_after {
                e.set_delay_ms(new_delay_ms);
            }
            if now < STOP || back_after.is_some_and(|back| now >= STOP + back) {
                for u in obs.until(now) {
                    e.ingest(u);
                }
            }
            for p in e.poll(now) {
                if p.kind == PacketKind::Media {
                    out.push((now, p));
                }
            }
        }
        (out, e)
    }

    /// A delay lowered around an OBS outage used to stay unreached for the rest of the
    /// broadcast: the new publish joined after the old tail plus the whole outage.
    // unit: needs frame-exact outage timing under an injected clock.
    #[test]
    fn a_delay_lowered_around_an_outage_is_reached_once_obs_is_back() {
        for (delay, change, back) in [
            (10_000, (4_000, 2_000), 5_000),
            (10_000, (4_000, 5_000), 5_000),
            (30_000, (10_000, 10_000), 15_000),
            (10_000, (4_900, 0), 5_000),
            // Turned off just before OBS stopped, with no keyframe left to cut to.
            (10_000, (-100, 0), 5_000),
            // Changed just after OBS returned, before its media could satisfy the delay.
            (10_000, (5_100, 1_000), 5_000),
            // Raised while viewers wait out the pause.
            (5_000, (8_900, 8_000), 4_000),
            // Raised later: the nearest keyframe that far back is before the outage.
            (5_000, (12_400, 8_000), 4_500),
        ] {
            let target = change.1;
            let (out, e) = outage(delay, change, Some(back), 90_000);
            assert_monotonic(&out.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>());
            let settled = 30_000 + back + target + 2 * GOP_MS;
            let mut last = [i64::MIN; 2];
            let mut seen = 0;
            for (at, p) in out.iter().filter(|(at, _)| *at >= settled) {
                let (tag, captured) = origin(p);
                let lag = at - captured;
                assert_eq!(
                    tag, b'B',
                    "{change:?}: the old tail is still airing at {at}"
                );
                assert!(
                    (target - 50..=target + GOP_MS + 100).contains(&lag),
                    "{change:?}: viewers get {lag} ms at {at}, asked for {target}"
                );
                let i = usize::from(p.track == Track::Audio);
                assert!(captured > last[i], "{change:?}: replayed at {at}");
                last[i] = captured;
                seen += 1;
            }
            assert!(seen > 2_000, "{change:?}: output stopped, {seen} packets");
            assert_eq!(e.stats().monotonic_corrections, 0);
            assert_eq!(e.stats().timing_resets, 0);
        }
    }

    /// Lowering the delay rounds to an older keyframe, which can sit behind what already aired.
    // unit: sweeps the cut against the keyframe grid under an injected clock.
    #[test]
    fn lowering_the_delay_while_the_tail_drains_never_replays() {
        for after in (100..9_500).step_by(300) {
            for lower in 1..=9 {
                let (out, _) = outage(10_000, (after, lower * 1_000), None, 45_000);
                let mut last = i64::MIN;
                for (at, p) in out.iter().filter(|(_, p)| p.track == Track::Video) {
                    let captured = origin(p).1;
                    assert!(
                        captured > last,
                        "to {lower} s after {after} ms: {captured} again at {at}, after {last}"
                    );
                    last = captured;
                }
                assert!(last >= 30_000 - 2 * VFRAME_MS, "the tail was cut at {last}");
            }
        }
    }

    fn origin_of_ingest(u: &Ingest) -> i64 {
        let mut ms = [0u8; 8];
        ms.copy_from_slice(&u.payload[1..9]);
        i64::from_le_bytes(ms)
    }

    #[test]
    fn sticky_target_stays_silent_once_reached() {
        // A delay that the ring can already satisfy is reached in the first seek, so the
        // ramp must never fire: steady-state drift inside the corrector's deadband must
        // not be mistaken for "still filling" and trigger a needless replay jump.
        let mut e = RelayEngine::new(&cfg(0, 120));
        let all = stream(80, 24);
        for h in all.iter().filter(|u| u.kind != PacketKind::Media) {
            e.ingest(h.clone());
        }
        let media = media_of(&all);

        let step = 20;
        let mut fed = vec![false; media.len()];
        let mut out = Vec::new();
        let mut requested = false;
        let mut settled_splices = None;
        let mut now = 0;
        while now <= 140_000 {
            for (i, u) in media.iter().enumerate() {
                if !fed[i] && u.dts <= now {
                    e.ingest(u.clone());
                    fed[i] = true;
                }
            }
            // Ask for 8 s once ~12 s of history exists: reachable at once, no ramp needed.
            if !requested && now >= 12_000 {
                e.set_delay_ms(8_000);
                requested = true;
            }
            out.extend(e.poll(now));
            if requested && settled_splices.is_none() && now >= 20_000 {
                settled_splices = Some(e.stats().splices);
            }
            now += step;
        }

        assert_monotonic(&out);
        let settled = settled_splices.expect("the delay never settled");
        assert_eq!(
            e.stats().splices,
            settled,
            "a reached sticky target must not re-splice during steady-state drift"
        );
        let delay = e.stats().current_delay_ms;
        assert!(
            (6_000..=10_000).contains(&delay),
            "the delay must hold ~8 s, got {delay}"
        );
    }
}
