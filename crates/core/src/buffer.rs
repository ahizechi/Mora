//! The always-recording ring buffer.
//!
//! Stores the already-encoded bitstream as a byte-bounded queue of [`Packet`]s in
//! arrival order, with a keyframe index for O(GOP-count) IDR seeks. Two behaviours
//! keep it safe:
//!
//! - **Eviction is coupled to the reader.** On overflow we evict the oldest *whole
//!   GOP*. If the read cursor sat inside the evicted region (only possible under an
//!   active delay), eviction advances the cursor to the next surviving IDR - a
//!   forced hard-cut that the caller must route through the splice + header-resend
//!   path. Eviction never touches packets at or ahead of the cursor.
//! - **Underrun** (reader meeting the writer / live edge) is explicit, never a panic.
//!
//! Time is **unwrapped**: DTS is `i64` monotonic milliseconds. The transport layer
//! reconstructs and unwraps the 32-bit RTMP timestamp before packets arrive here, so
//! the ring never has to reason about the 49.7-day wrap.

use std::collections::VecDeque;

/// Which elementary stream a packet belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Video,
    Audio,
    /// OBS's Twitch VOD Track: a second AAC track that only Twitch is sent.
    VodAudio,
}

impl Track {
    /// How many tracks a stream can hold, for state kept per track.
    pub const COUNT: usize = 3;

    /// This track's slot in per-track state.
    pub const fn index(self) -> usize {
        match self {
            Track::Video => 0,
            Track::Audio => 1,
            Track::VodAudio => 2,
        }
    }
}

/// Fixed per-record overhead (struct + allocator/padding + FLV/chunk framing) added
/// to the payload length for capacity accounting, so the byte budget is honest
/// rather than a payload-only floor.
pub const RECORD_OVERHEAD_BYTES: u64 = 64;

/// One buffered, already-encoded media packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub track: Track,
    /// Unwrapped source DTS in milliseconds (monotonic per track).
    pub dts: i64,
    /// Composition time `CTS = PTS − DTS` (video); 0 for audio.
    pub cts: i32,
    /// True only for a spliceable video IDR (key frame carrying NALUs).
    pub is_idr: bool,
    /// The encoded FLV tag body.
    pub payload: Vec<u8>,
}

impl Packet {
    /// Bytes this record charges against the ring capacity.
    pub fn size(&self) -> u64 {
        self.payload.len() as u64 + RECORD_OVERHEAD_BYTES
    }
}

/// An entry in the keyframe index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyFrame {
    seq: u64,
    dts: i64,
}

/// Result of a [`RingBuffer::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushReport {
    /// Whole GOPs evicted to stay within capacity.
    pub evicted_gops: u32,
    /// Set when eviction advanced the read cursor past where it sat (a forced
    /// hard-cut): the DTS of the surviving IDR the reader was moved to. The caller
    /// must re-send cached headers and splice at this point.
    pub forced_cut_to_dts: Option<i64>,
}

/// Outcome of a delay seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekOutcome {
    /// The read cursor moved to an IDR at this DTS; resulting delay in ms.
    Moved { to_dts: i64, delay_ms: i64 },
    /// A suitable IDR exists but the cursor was **already** there - or, on a
    /// forward-only live seek, is already past it. Nothing moved, so the caller must
    /// **not** arm a splice: the cursor may be sitting mid-GOP and a splice can only
    /// resolve on an IDR (see [`RingBuffer::seek_forward_to_idr`]).
    Unchanged { delay_ms: i64 },
    /// No suitable IDR exists yet (e.g. buffer hasn't seen a keyframe); cursor unchanged.
    NoKeyframe,
}

/// The always-recording, byte-bounded ring buffer with a trailing read cursor.
#[derive(Debug)]
pub struct RingBuffer {
    packets: VecDeque<Packet>,
    /// Sequence number of `packets.front()`. Monotonic; survives eviction.
    first_seq: u64,
    /// Sequence number to assign to the next pushed packet (`first_seq + len`).
    next_seq: u64,
    /// Sequence of the next packet the reader will emit. `first_seq ..= next_seq`.
    read_seq: u64,
    keyframes: VecDeque<KeyFrame>,
    total_bytes: u64,
    capacity_bytes: u64,
    retention_ms: Option<i64>,
    last_dts: i64,
}

impl RingBuffer {
    /// Create a ring bounded to `capacity_bytes` (see [`crate::config::Config::ring_capacity_bytes`]).
    pub fn new(capacity_bytes: u64) -> Self {
        RingBuffer {
            packets: VecDeque::new(),
            first_seq: 0,
            next_seq: 0,
            read_seq: 0,
            keyframes: VecDeque::new(),
            total_bytes: 0,
            capacity_bytes: capacity_bytes.max(1),
            retention_ms: None,
            last_dts: 0,
        }
    }

    pub fn set_retention_ms(&mut self, retention_ms: i64) {
        self.retention_ms = Some(retention_ms.max(0));
    }

    pub fn span_ms(&self) -> i64 {
        self.packets
            .front()
            .map_or(0, |p| (self.last_dts - p.dts).max(0))
    }

    /// Append a packet at the write head, then enforce the capacity bound.
    pub fn push(&mut self, packet: Packet) -> PushReport {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.total_bytes += packet.size();
        self.last_dts = self.last_dts.max(packet.dts);
        if packet.is_idr {
            self.keyframes.push_back(KeyFrame {
                seq,
                dts: packet.dts,
            });
        }
        self.packets.push_back(packet);
        self.enforce_capacity()
    }

    fn enforce_capacity(&mut self) -> PushReport {
        let mut report = PushReport::default();
        // Never evict below one whole GOP: keep evicting only while a *second*
        // keyframe exists to anchor the surviving oldest GOP.
        while self.keyframes.len() >= 2
            && (self.total_bytes > self.capacity_bytes
                || self
                    .retention_ms
                    .is_some_and(|age| self.last_dts - self.keyframes[1].dts >= age))
        {
            let boundary = self.keyframes[1];
            // Reader protection: only advance the cursor if it sat in the evicted
            // region. Packets at/ahead of the cursor are never evicted.
            if self.read_seq < boundary.seq {
                self.read_seq = boundary.seq;
                report.forced_cut_to_dts = Some(boundary.dts);
            }
            while self.first_seq < boundary.seq {
                let p = self.packets.pop_front().expect("len tracks seq range");
                self.total_bytes -= p.size();
                self.first_seq += 1;
            }
            self.keyframes.pop_front(); // the evicted GOP's anchor
            report.evicted_gops += 1;
        }

        // Hard bound: if we're STILL over capacity - no second IDR to anchor a
        // whole-GOP eviction, or a pathologically long GOP with no keyframes - drop the
        // oldest individual packets so RAM can never exceed the hard limit, even for one packet.
        while self.total_bytes > self.capacity_bytes && !self.packets.is_empty() {
            let p = self.packets.pop_front().expect("non-empty");
            self.total_bytes -= p.size();
            if self.keyframes.front().map(|k| k.seq) == Some(self.first_seq) {
                self.keyframes.pop_front();
            }
            self.first_seq += 1;
            if self.read_seq < self.first_seq {
                self.read_seq = self.first_seq;
                report.forced_cut_to_dts =
                    Some(self.packets.front().map_or(self.last_dts, |p| p.dts));
            }
        }
        report
    }

    // ---- reader ----

    /// The next packet the reader would emit, or `None` on underrun (cursor at the
    /// live edge).
    pub fn peek_read(&self) -> Option<&Packet> {
        self.index_of(self.read_seq).map(|i| &self.packets[i])
    }

    /// Advance the read cursor by one packet. No-op on underrun.
    pub fn advance_read(&mut self) -> bool {
        if self.read_seq < self.next_seq {
            self.read_seq += 1;
            true
        } else {
            false
        }
    }

    /// True when media is buffered *behind* the packet at the cursor - output that is late
    /// has something waiting, rather than live input that itself arrived late. The VOD track
    /// arrives in step with the stream's audio, so the other frame of that pair is not one.
    pub fn has_backlog(&self) -> bool {
        let Some(at) = self.index_of(self.read_seq) else {
            return false;
        };
        let cursor = &self.packets[at];
        self.packets.iter().skip(at + 1).any(|p| {
            let twin =
                cursor.track == Track::VodAudio && p.track == Track::Audio && p.dts == cursor.dts;
            p.track != Track::VodAudio && !twin
        })
    }

    /// True when the reader has caught the writer (nothing buffered ahead).
    pub fn is_underrun(&self) -> bool {
        self.read_seq >= self.next_seq
    }

    // ---- delay seeks ----

    /// Add/adjust delay: move the read cursor back to the newest IDR whose DTS is at
    /// or before `head − target_delay_ms`. Replays the intervening seconds.
    pub fn seek_to_delay(&mut self, target_delay_ms: i64) -> SeekOutcome {
        let target_dts = self.last_dts - target_delay_ms.max(0);
        // Nothing old enough yet: fall back to the oldest IDR we have.
        let kf = self
            .idr_at_or_before(target_dts)
            .or_else(|| self.keyframes.front().copied());
        match kf {
            Some(kf) => self.move_cursor_to(kf),
            None => SeekOutcome::NoKeyframe,
        }
    }

    /// [`seek_to_delay`](Self::seek_to_delay) that never moves back: reports `Unchanged` when
    /// the cursor is already at or past that IDR. Lowering a delay rounds to an older IDR,
    /// which can sit behind the cursor and would replay what already aired.
    pub fn seek_forward_to_delay(&mut self, target_delay_ms: i64) -> SeekOutcome {
        match self.idr_at_or_before(self.last_dts - target_delay_ms.max(0)) {
            Some(kf) if kf.seq > self.read_seq => self.move_cursor_to(kf),
            Some(_) => SeekOutcome::Unchanged {
                delay_ms: self.current_delay_ms(),
            },
            None => SeekOutcome::NoKeyframe,
        }
    }

    /// The delay the newest IDR at or before `head − target_delay_ms` would give, when that
    /// IDR is at or ahead of the cursor.
    pub fn forward_delay_ms(&self, target_delay_ms: i64) -> Option<i64> {
        self.idr_at_or_before(self.last_dts - target_delay_ms.max(0))
            .filter(|kf| kf.seq >= self.read_seq)
            .map(|kf| self.last_dts - kf.dts)
    }

    /// Remove delay (v1 hard-cut): move the read cursor forward to the newest IDR,
    /// dropping the buffered seconds between the old cursor and the live edge.
    ///
    /// Reports [`SeekOutcome::Unchanged`] when the cursor is already at or past that
    /// IDR - the common case at zero delay, where the cursor sits mid-GOP ahead of the
    /// last keyframe. Reporting `Moved` there used to arm a splice the cursor could
    /// never satisfy, freezing egress until eviction swept past it.
    pub fn seek_to_live(&mut self) -> SeekOutcome {
        match self.keyframes.back().copied() {
            // Only ever move forward on a remove.
            Some(kf) if kf.seq > self.read_seq => self.move_cursor_to(kf),
            Some(_) => SeekOutcome::Unchanged {
                delay_ms: self.current_delay_ms(),
            },
            None => SeekOutcome::NoKeyframe,
        }
    }

    /// Move the read cursor **forward** to the first IDR at or after it, hard-cutting
    /// past whatever sits in between.
    ///
    /// This is the escape hatch for a pending splice whose cursor is *not* on a
    /// keyframe (e.g. after [`crate::engine::RelayEngine::on_reconnect`] at zero
    /// delay). A splice can only land on an IDR, but the cursor only advances by
    /// emitting - so without this the reader would stall mid-GOP indefinitely.
    /// Returns [`SeekOutcome::NoKeyframe`] when no IDR has been buffered at or after
    /// the cursor yet; the caller should simply wait for the next one.
    pub fn seek_forward_to_idr(&mut self) -> SeekOutcome {
        let idx = self.keyframes.partition_point(|k| k.seq < self.read_seq);
        match self.keyframes.get(idx).copied() {
            Some(kf) => self.move_cursor_to(kf),
            None => SeekOutcome::NoKeyframe,
        }
    }

    /// Park the cursor on `kf`, reporting whether that actually moved it.
    fn move_cursor_to(&mut self, kf: KeyFrame) -> SeekOutcome {
        let delay_ms = self.last_dts - kf.dts;
        if kf.seq == self.read_seq {
            return SeekOutcome::Unchanged { delay_ms };
        }
        self.read_seq = kf.seq;
        SeekOutcome::Moved {
            to_dts: kf.dts,
            delay_ms,
        }
    }

    // ---- observability / queries ----

    /// Current delay in ms: distance from the read cursor to the live edge.
    pub fn current_delay_ms(&self) -> i64 {
        self.last_dts - self.read_dts()
    }

    /// The deepest delay the ring can currently satisfy: the distance from the live
    /// head back to the **oldest buffered IDR**. A request for more than this is capped
    /// here by [`seek_to_delay`](Self::seek_to_delay) (it falls back to that oldest IDR)
    /// until enough history accumulates. It climbs at 1× from stream start until the
    /// buffer is full, then holds at the ring's span. `0` before the first keyframe.
    ///
    /// This is the signal for both the engine's sticky-target ramp and the UI's
    /// "building buffer" readout: it is what actually fills, whereas the *applied*
    /// delay stays flat at the capped value until the ramp completes it.
    pub fn reachable_delay_ms(&self) -> i64 {
        self.keyframes
            .front()
            .map(|kf| self.last_dts - kf.dts)
            .unwrap_or(0)
    }

    /// Bytes currently held.
    pub fn buffered_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// DTS distance between the two newest buffered keyframes - the **measured** GOP length of
    /// what the publisher is actually sending, not the configured one. `0` until two keyframes
    /// exist.
    ///
    /// The newest pair (rather than an average over the ring) so a mid-stream encoder change is
    /// visible immediately; over a minutes-deep ring an average would lag by minutes. It is
    /// worth surfacing because splice granularity is one GOP: past ~4 s
    /// seeking and latency degrade, and past 10 s Twitch disables the SOURCE quality option. The
    /// operator can only act on that if something tells them.
    pub fn observed_gop_ms(&self) -> i64 {
        let n = self.keyframes.len();
        if n < 2 {
            return 0;
        }
        self.keyframes[n - 1].dts - self.keyframes[n - 2].dts
    }

    /// Configured capacity in bytes.
    pub fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }

    /// DTS of the live write head (last packet pushed).
    pub fn head_dts(&self) -> i64 {
        self.last_dts
    }

    /// DTS of the oldest buffered packet, if any.
    pub fn oldest_dts(&self) -> Option<i64> {
        self.packets.front().map(|p| p.dts)
    }

    // ---- internals ----

    /// First DTS at or after the read cursor on `track`. Used at a splice to compute
    /// each track's `first_src` for the timestamp rewrite (`timestamp::Rewriter::splice`).
    pub fn first_dts_from_cursor(&self, track: Track) -> Option<i64> {
        let start = self.index_of(self.read_seq)?;
        self.packets
            .iter()
            .skip(start)
            .find(|p| p.track == track)
            .map(|p| p.dts)
    }

    /// Snap the read cursor **back** to the audio frame nearest-but-**not**-after
    /// `video_dts` (the IDR the cursor currently sits on), so audio starts aligned to the
    /// video IDR. Scans a bounded window back from the cursor - audio
    /// just before an IDR is only a few interleaved packets away, so this stays O(1) on a
    /// long buffer. On success the cursor is moved onto that audio frame and its DTS is
    /// returned; the caller must then skip the stale pre-IDR **video** between it and the
    /// IDR (the engine's splice floor). Returns `None` (cursor unchanged) when no earlier
    /// audio is buffered - the caller falls back to the first audio at/after the IDR.
    /// Audio before `not_before` (the IDR's input epoch) never counts: it belongs to the
    /// previous OBS publish, and aligning to it would keep the outage in the output.
    pub fn snap_audio_before_cursor(&mut self, video_dts: i64, not_before: i64) -> Option<i64> {
        let idr_idx = self.index_of(self.read_seq)?;
        const MAX_SNAP_SCAN: usize = 256;
        let window_start = idr_idx.saturating_sub(MAX_SNAP_SCAN);
        for i in (window_start..idr_idx).rev() {
            let p = &self.packets[i];
            if p.dts < not_before {
                break;
            }
            if p.track == Track::Audio && p.dts <= video_dts {
                self.read_seq = self.first_seq + i as u64;
                return Some(p.dts);
            }
        }
        None
    }

    /// Whether the packet at the read cursor is a spliceable IDR.
    pub fn cursor_is_idr(&self) -> bool {
        self.peek_read().map(|p| p.is_idr).unwrap_or(false)
    }

    /// DTS at the read cursor, or the live edge on underrun.
    fn read_dts(&self) -> i64 {
        self.index_of(self.read_seq)
            .map(|i| self.packets[i].dts)
            .unwrap_or(self.last_dts)
    }

    /// Physical index into `packets` for a sequence number, if buffered.
    fn index_of(&self, seq: u64) -> Option<usize> {
        if seq >= self.first_seq && seq < self.next_seq {
            Some((seq - self.first_seq) as usize)
        } else {
            None
        }
    }

    /// Newest keyframe whose DTS is `<= dts`. Keyframes are DTS-ascending.
    fn idr_at_or_before(&self, dts: i64) -> Option<KeyFrame> {
        self.keyframes.iter().rev().find(|k| k.dts <= dts).copied()
    }
}

// unit: frame-exact engine rules.
#[cfg(test)]
mod tests {
    use super::*;

    fn vpkt(dts: i64, is_idr: bool, bytes: usize) -> Packet {
        Packet {
            track: Track::Video,
            dts,
            cts: 0,
            is_idr,
            payload: vec![0u8; bytes],
        }
    }
    fn apkt(dts: i64, bytes: usize) -> Packet {
        Packet {
            track: Track::Audio,
            dts,
            cts: 0,
            is_idr: false,
            payload: vec![0u8; bytes],
        }
    }

    /// Push a 2s GOP starting at `start_dts`: an IDR + a few inter/audio packets.
    fn push_gop(rb: &mut RingBuffer, start_dts: i64, payload: usize) -> PushReport {
        let mut last = PushReport::default();
        last = merge(last, rb.push(vpkt(start_dts, true, payload)));
        last = merge(last, rb.push(apkt(start_dts, payload / 4)));
        last = merge(last, rb.push(vpkt(start_dts + 1000, false, payload)));
        last = merge(last, rb.push(apkt(start_dts + 1000, payload / 4)));
        last
    }
    fn merge(a: PushReport, b: PushReport) -> PushReport {
        PushReport {
            evicted_gops: a.evicted_gops + b.evicted_gops,
            forced_cut_to_dts: b.forced_cut_to_dts.or(a.forced_cut_to_dts),
        }
    }

    #[test]
    fn push_accounts_bytes_and_backlog() {
        let mut rb = RingBuffer::new(1_000_000);
        rb.push(vpkt(0, true, 100));
        assert!(
            !rb.has_backlog(),
            "the cursor packet alone is not a backlog"
        );
        rb.push(apkt(0, 20));
        assert!(rb.has_backlog());
        assert_eq!(rb.buffered_bytes(), (100 + 64) + (20 + 64));
        rb.advance_read();
        assert!(!rb.has_backlog());

        // The VOD track's frame beside the stream's own, in either order, is not media waiting.
        let vod = |dts| Packet {
            track: Track::VodAudio,
            ..apkt(dts, 20)
        };
        rb.push(vod(0));
        assert!(!rb.has_backlog());
        rb.advance_read();
        rb.advance_read();
        rb.push(vod(21));
        rb.push(apkt(21, 20));
        assert!(!rb.has_backlog());
        rb.push(vod(42));
        rb.push(apkt(42, 20));
        assert!(rb.has_backlog());
    }

    #[test]
    fn reader_emits_in_order_then_underruns() {
        let mut rb = RingBuffer::new(1_000_000);
        rb.push(vpkt(0, true, 10));
        rb.push(vpkt(1000, false, 10));
        assert_eq!(rb.peek_read().unwrap().dts, 0);
        assert!(rb.advance_read());
        assert_eq!(rb.peek_read().unwrap().dts, 1000);
        assert!(rb.advance_read());
        assert!(rb.is_underrun());
        assert!(rb.peek_read().is_none());
        assert!(!rb.advance_read());
    }

    #[test]
    fn seek_to_delay_lands_on_idr_at_or_before_target() {
        let mut rb = RingBuffer::new(100_000_000);
        for g in 0..10 {
            push_gop(&mut rb, g * 2000, 100); // IDRs at 0,2000,4000,...,18000
        }
        // head is 19000 (last inter). Ask for 5s delay → target 14000 → newest IDR ≤14000 = 14000.
        match rb.seek_to_delay(5000) {
            SeekOutcome::Moved { to_dts, .. } => assert_eq!(to_dts, 14000),
            o => panic!("{o:?}"),
        }
        // The reader now points at the IDR at 14000.
        assert_eq!(rb.peek_read().unwrap().dts, 14000);
        assert!(rb.peek_read().unwrap().is_idr);
    }

    #[test]
    fn seek_to_live_moves_forward_to_newest_idr_and_drops() {
        let mut rb = RingBuffer::new(100_000_000);
        for g in 0..6 {
            push_gop(&mut rb, g * 2000, 100); // IDRs 0..10000
        }
        rb.seek_to_delay(8000); // go back near the start
        assert!(rb.current_delay_ms() >= 8000);
        // Remove → jump forward to the newest IDR (10000), dropping the middle.
        match rb.seek_to_live() {
            SeekOutcome::Moved { to_dts, .. } => assert_eq!(to_dts, 10000),
            o => panic!("{o:?}"),
        }
        assert_eq!(rb.peek_read().unwrap().dts, 10000);
    }

    #[test]
    fn eviction_drops_oldest_whole_gop_over_capacity() {
        // Capacity fits ~3 GOPs; pushing a 4th evicts the oldest.
        let gop_bytes = 2 * (100 + 64) + 2 * (25 + 64); // per push_gop
        let cap = (gop_bytes as u64) * 3 + 10;
        let mut rb = RingBuffer::new(cap);
        let mut evicted = 0;
        for g in 0..3 {
            evicted += push_gop(&mut rb, g * 2000, 100).evicted_gops;
        }
        assert_eq!(evicted, 0);
        let r = push_gop(&mut rb, 3 * 2000, 100);
        assert!(r.evicted_gops >= 1, "4th GOP should evict the oldest");
        assert!(rb.buffered_bytes() <= cap);
    }

    #[test]
    fn eviction_under_delay_forces_a_reducing_hard_cut() {
        // A reader parked behind, while the writer races ahead, would push the
        // ring unbounded. Eviction instead advances the reader (forced cut): it moves
        // FORWARD onto a surviving IDR - content is dropped - and memory stays bounded.
        let gop_bytes = 2 * (100 + 64) + 2 * (25 + 64);
        let cap = (gop_bytes as u64) * 3 + 10;
        let mut rb = RingBuffer::new(cap);
        for g in 0..3 {
            push_gop(&mut rb, g * 2000, 100);
        }
        // Park the reader at the very oldest IDR and never advance it.
        rb.seek_to_delay(1_000_000);
        assert_eq!(rb.peek_read().unwrap().dts, 0);

        // Push more GOPs → eviction must overrun the parked reader at least once.
        let mut forced = None;
        for g in 3..8 {
            let r = push_gop(&mut rb, g * 2000, 100);
            forced = forced.or(r.forced_cut_to_dts);
        }
        assert!(
            forced.is_some(),
            "eviction should force a hard-cut on the parked reader"
        );
        // The reader was dragged FORWARD past where it was parked (content dropped)…
        assert!(
            rb.peek_read().unwrap().dts > 0,
            "forced cut must move the reader forward"
        );
        // …it still sits on a spliceable IDR…
        assert!(rb.peek_read().unwrap().is_idr);
        // …and memory stayed bounded rather than growing without limit.
        assert!(rb.buffered_bytes() <= cap);
    }

    #[test]
    fn a_reader_kept_at_the_live_edge_is_never_cut() {
        // A reader that keeps draining to the live edge always stays ahead of the
        // eviction boundary, so eviction never force-cuts it.
        let gop_bytes = 2 * (100 + 64) + 2 * (25 + 64);
        let cap = (gop_bytes as u64) * 3 + 10;
        let mut rb = RingBuffer::new(cap);
        for g in 0..12 {
            let r = push_gop(&mut rb, g * 2000, 100);
            assert!(
                r.forced_cut_to_dts.is_none(),
                "a drained (live-edge) reader must never be cut"
            );
            // Drain everything buffered ahead back to the live edge.
            while rb.advance_read() {}
        }
        assert!(rb.is_underrun(), "reader ends at the live edge");
    }

    #[test]
    fn hard_bound_caps_memory_even_without_a_second_idr() {
        // With no second IDR to anchor a whole-GOP eviction, the ring must STILL cap
        // RAM by dropping the oldest packets - never grow without bound.
        let mut rb = RingBuffer::new(1000); // ~6 packets of 164 bytes
        rb.push(vpkt(0, true, 100)); // one IDR, then a long run of inter frames
        let mut forced = false;
        for i in 1..60 {
            forced |= rb
                .push(vpkt(i * 40, false, 100))
                .forced_cut_to_dts
                .is_some();
        }
        assert!(
            rb.buffered_bytes() <= 1000,
            "hard bound must cap memory ({} > 1000)",
            rb.buffered_bytes()
        );
        assert!(rb.buffered_bytes() > 0);
        assert!(
            forced,
            "reader is forced forward as the oldest packets drop"
        );
        // The stale IDR fell out of the keyframe index once evicted.
        assert_eq!(rb.seek_to_delay(1_000_000), SeekOutcome::NoKeyframe);
    }

    #[test]
    fn seek_with_no_keyframe_reports_nokeyframe() {
        let mut rb = RingBuffer::new(1_000_000);
        rb.push(apkt(0, 10)); // audio only, no IDR yet
        assert_eq!(rb.seek_to_delay(1000), SeekOutcome::NoKeyframe);
        assert_eq!(rb.seek_to_live(), SeekOutcome::NoKeyframe);
    }

    /// The measured GOP length: nothing to report until two keyframes exist, then the spacing of
    /// the newest pair - so a publisher that changes its keyframe interval mid-stream is reflected
    /// on the next GOP rather than averaged away.
    #[test]
    fn observed_gop_tracks_the_newest_keyframe_pair() {
        let mut rb = RingBuffer::new(100_000_000);
        assert_eq!(rb.observed_gop_ms(), 0, "nothing seen yet");
        push_gop(&mut rb, 0, 10);
        assert_eq!(rb.observed_gop_ms(), 0, "one keyframe is not an interval");
        push_gop(&mut rb, 2000, 10);
        assert_eq!(rb.observed_gop_ms(), 2000);
        push_gop(&mut rb, 4000, 10);
        assert_eq!(rb.observed_gop_ms(), 2000);
        // A long GOP shows up at once, not diluted by the 2 s history behind it.
        push_gop(&mut rb, 16_000, 10);
        assert_eq!(rb.observed_gop_ms(), 12_000);
    }

    #[test]
    fn current_delay_is_zero_at_live_edge() {
        let mut rb = RingBuffer::new(1_000_000);
        push_gop(&mut rb, 0, 10);
        push_gop(&mut rb, 2000, 10);
        rb.seek_to_live();
        // Drain to the live edge.
        while rb.advance_read() {}
        assert_eq!(rb.current_delay_ms(), 0);
    }

    /// Regression: a live seek that cannot move the cursor forward must
    /// say so: the engine arms a splice on `Moved`, and a splice armed while the
    /// cursor sits mid-GOP can only resolve on an IDR the cursor will never reach.
    #[test]
    fn seek_to_live_reports_unchanged_when_the_cursor_cannot_move_forward() {
        let mut rb = RingBuffer::new(1_000_000);
        push_gop(&mut rb, 0, 10);
        push_gop(&mut rb, 2000, 10); // newest IDR at 2000
        rb.seek_to_live();
        assert!(rb.cursor_is_idr(), "parked on the newest IDR");

        // Already exactly on it → no movement.
        assert!(matches!(rb.seek_to_live(), SeekOutcome::Unchanged { .. }));

        // Past it, mid-GOP → still no movement, and crucially not `Moved`.
        rb.advance_read();
        assert!(!rb.cursor_is_idr());
        let at = rb.peek_read().unwrap().dts;
        assert!(matches!(rb.seek_to_live(), SeekOutcome::Unchanged { .. }));
        assert_eq!(rb.peek_read().unwrap().dts, at, "cursor must not move back");
    }

    #[test]
    fn seek_to_delay_reports_unchanged_when_it_reselects_the_same_idr() {
        let mut rb = RingBuffer::new(100_000_000);
        for g in 0..6 {
            push_gop(&mut rb, g * 2000, 100); // IDRs 0..10000, head 11000
        }
        assert!(matches!(rb.seek_to_delay(5000), SeekOutcome::Moved { .. }));
        // A smaller nudge moves the target DTS later (11000 − 4500 = 6500) but stays
        // inside the same GOP [6000, 8000), so it reselects IDR 6000: no splice should be
        // armed for it. (A *larger* delay would push the target earlier and cross into an
        // older GOP - that is a real move, not this Unchanged case.)
        assert!(matches!(
            rb.seek_to_delay(4500),
            SeekOutcome::Unchanged { .. }
        ));
    }

    #[test]
    fn seek_forward_to_idr_hard_cuts_to_the_next_keyframe() {
        let mut rb = RingBuffer::new(100_000_000);
        push_gop(&mut rb, 0, 10);
        push_gop(&mut rb, 2000, 10);
        push_gop(&mut rb, 4000, 10);
        rb.seek_to_delay(10_000); // oldest IDR (0)
        rb.advance_read(); // mid-GOP

        match rb.seek_forward_to_idr() {
            SeekOutcome::Moved { to_dts, .. } => assert_eq!(to_dts, 2000),
            o => panic!("{o:?}"),
        }
        assert!(rb.cursor_is_idr());
        // Already on an IDR → nothing to do.
        assert!(matches!(
            rb.seek_forward_to_idr(),
            SeekOutcome::Unchanged { .. }
        ));
    }

    #[test]
    fn seek_forward_to_idr_reports_nokeyframe_past_the_last_idr() {
        let mut rb = RingBuffer::new(1_000_000);
        push_gop(&mut rb, 0, 10);
        rb.seek_to_live();
        rb.advance_read(); // past the only IDR
        assert_eq!(rb.seek_forward_to_idr(), SeekOutcome::NoKeyframe);
    }
}
