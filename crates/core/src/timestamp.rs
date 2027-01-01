//! Per-track timestamp rewrite - the highest-risk part of the core.
//!
//! On every splice (the read cursor jumps to a new IDR) the source DTS sequence has
//! a discontinuity. The [`Rewriter`] chooses a single output offset that keeps **both
//! video and audio output DTS strictly increasing**, while **preserving each packet's
//! `CTS = PTS − DTS`** (B-frame order).
//!
//! ### Why a single video-derived offset is not enough
//! The audio cut can land up to one AAC frame (~21.3 ms) *before* the video IDR, so an
//! offset computed only from the video track can push the first post-splice audio DTS
//! *below* the last audio DTS already sent - a backward, invalid timestamp. The fix is
//! to take the **max over both tracks**:
//!
//! ```text
//! offset = max over t ∈ {video, audio} of ( last_out_dts[t] − first_src_dts[t] + one_frame[t] )
//! ```
//!
//! which makes the first post-splice packet of *each* track land exactly one frame
//! after that track's last sent DTS (or later). A defensive per-track clamp backs it up.

use crate::buffer::Track;

/// Nominal integer AAC frame duration in ms: 1024 samples at 48 kHz is 21.333 ms. The
/// per-splice A/V snap residual is accumulated by [`ResidualCarry`] for observability.
pub const AAC_FRAME_MS_NOMINAL: i64 = 21;

/// Output timestamps for one packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutTs {
    /// Rewritten decode timestamp (ms), strictly increasing per track.
    pub dts: i64,
    /// Presentation timestamp `= dts + cts` (ms); preserves B-frame order.
    pub pts: i64,
}

/// Stateful per-track DTS rewriter. One instance drives the whole egress stream; call
/// [`Rewriter::splice`] whenever the read cursor jumps, then [`Rewriter::rewrite`] for
/// every emitted packet in emission (interleaved) order.
#[derive(Debug)]
pub struct Rewriter {
    /// Last output DTS per track (`None` until the first packet of that track).
    last_out: [Option<i64>; Track::COUNT],
    /// Current additive offset: `out_dts = src_dts + offset` (before the clamp).
    offset: i64,
    started: bool,
    video_frame_ms: i64,
    audio_frame_ms: i64,
    splices: u64,
    /// Times the defensive monotonic clamp had to fire. Should stay 0 with a correct
    /// offset; a non-zero value is a red flag surfaced to observability.
    monotonic_corrections: u64,
}

impl Rewriter {
    /// `video_frame_ms` / `audio_frame_ms` are the minimum per-track spacing enforced
    /// after a splice (e.g. 16–33 ms video, ~21 ms audio).
    pub fn new(video_frame_ms: i64, audio_frame_ms: i64) -> Self {
        Rewriter {
            last_out: [None; Track::COUNT],
            offset: 0,
            started: false,
            video_frame_ms: video_frame_ms.max(1),
            audio_frame_ms: audio_frame_ms.max(1),
            splices: 0,
            monotonic_corrections: 0,
        }
    }

    /// Reset the output timeline for a fresh egress session (e.g. a Twitch reconnect):
    /// the next [`splice`](Self::splice) re-normalises so the new session's output DTS
    /// starts near 0 instead of continuing from the old (large) value.
    pub fn reset(&mut self) {
        self.last_out = [None; Track::COUNT];
        self.offset = 0;
        self.started = false;
    }

    fn frame_ms(&self, t: Track) -> i64 {
        match t {
            Track::Video => self.video_frame_ms,
            Track::Audio | Track::VodAudio => self.audio_frame_ms,
        }
    }

    /// Recompute the offset for a new segment. `*_first_src` are the first source DTS
    /// of the new segment on each track (the IDR's DTS for video; the snapped AAC
    /// frame's DTS for audio). Any may be `None` if that track isn't present.
    pub fn splice(
        &mut self,
        video_first_src: Option<i64>,
        audio_first_src: Option<i64>,
        vod_first_src: Option<i64>,
    ) {
        if !self.started {
            // First segment: normalise so the earliest track starts at output DTS 0.
            let base = [video_first_src, audio_first_src, vod_first_src]
                .into_iter()
                .flatten()
                .min();
            if let Some(b) = base {
                self.offset = -b;
                self.started = true;
                self.splices += 1;
            }
            return;
        }

        // offset = max over present tracks of (last_out − first_src + one_frame).
        let mut cand: Option<i64> = None;
        for (t, first) in [
            (Track::Video, video_first_src),
            (Track::Audio, audio_first_src),
            (Track::VodAudio, vod_first_src),
        ] {
            if let (Some(last), Some(first)) = (self.last_out[t.index()], first) {
                let c = last - first + self.frame_ms(t);
                cand = Some(cand.map_or(c, |prev| prev.max(c)));
            }
        }
        if let Some(c) = cand {
            self.offset = c;
        }
        self.splices += 1;
    }

    /// Rewrite one emitted packet. Applies the offset, then a defensive per-track
    /// monotonic clamp, and preserves CTS.
    pub fn rewrite(&mut self, track: Track, src_dts: i64, cts: i32) -> OutTs {
        let i = track.index();
        let mut out_dts = src_dts + self.offset;
        if let Some(last) = self.last_out[i] {
            if out_dts <= last {
                out_dts = last + self.frame_ms(track);
                self.monotonic_corrections += 1;
            }
        }
        self.last_out[i] = Some(out_dts);
        OutTs {
            dts: out_dts,
            pts: out_dts + cts as i64,
        }
    }

    /// Current additive offset (observability).
    pub fn offset(&self) -> i64 {
        self.offset
    }
    /// Number of splices processed.
    pub fn splices(&self) -> u64 {
        self.splices
    }
    /// Number of times the defensive monotonic clamp fired (should be 0).
    pub fn monotonic_corrections(&self) -> u64 {
        self.monotonic_corrections
    }
}

/// Accumulates the per-splice snap residual so long-run A/V drift can be monitored.
/// A 2 s IDR is 93.75 AAC frames, so residuals never sum to whole frames on
/// their own - carrying them lets the relay observe (and, later, compensate) drift.
#[derive(Debug, Default, Clone, Copy)]
pub struct ResidualCarry {
    accum_ms: i64,
    splices: u64,
}

impl ResidualCarry {
    pub fn new() -> Self {
        Self::default()
    }
    /// Fold in one splice's residual; returns the running total.
    pub fn add(&mut self, residual_ms: i64) -> i64 {
        self.accum_ms += residual_ms;
        self.splices += 1;
        self.accum_ms
    }
    /// Running accumulated residual in ms.
    pub fn total_ms(&self) -> i64 {
        self.accum_ms
    }
}

// unit: timestamp rebasing at millisecond precision.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_segment_normalises_to_zero() {
        let mut rw = Rewriter::new(16, 21);
        rw.splice(Some(5000), Some(5010), None);
        assert_eq!(rw.rewrite(Track::Video, 5000, 0).dts, 0);
        assert_eq!(rw.rewrite(Track::Audio, 5010, 0).dts, 10);
    }

    #[test]
    fn cts_is_preserved() {
        let mut rw = Rewriter::new(16, 21);
        rw.splice(Some(0), None, None);
        let out = rw.rewrite(Track::Video, 100, 33);
        assert_eq!(out.dts, 100);
        assert_eq!(out.pts, 133, "pts = dts + cts");
        // Negative CTS (B-frame reorder) preserved too.
        let out2 = rw.rewrite(Track::Video, 116, -8);
        assert_eq!(out2.pts, out2.dts - 8);
    }

    /// The key case: a naïve single video-derived offset would push the first
    /// post-splice audio DTS *backward*; the max-over-tracks offset must not.
    #[test]
    fn max_offset_prevents_audio_going_backward() {
        let mut rw = Rewriter::new(16, 21);
        rw.splice(Some(0), Some(0), None);
        // End segment 1 with audio output *ahead* of video output.
        let last_v = rw.rewrite(Track::Video, 1000, 0).dts; // 1000
        let last_a = rw.rewrite(Track::Audio, 1010, 0).dts; // 1010
        assert_eq!((last_v, last_a), (1000, 1010));

        // Splice back: video IDR at src 500, audio snapped to 490 (nearest-not-after).
        rw.splice(Some(500), Some(490), None);

        // What a naïve VIDEO-ONLY offset would have produced for audio:
        let naive_video_offset = 1000 - 500 + 16; // 516
        let naive_audio_out = 490 + naive_video_offset; // 1006
        assert!(
            naive_audio_out < last_a,
            "naive offset would go backward (1006 < 1010)"
        );

        // The real rewriter keeps both tracks strictly increasing.
        let v = rw.rewrite(Track::Video, 500, 0).dts;
        let a = rw.rewrite(Track::Audio, 490, 0).dts;
        assert!(v > last_v, "video out must increase: {v} > {last_v}");
        assert!(a > last_a, "audio out must increase: {a} > {last_a}");
        assert!(
            a >= last_a + 21,
            "audio out must be ≥ one frame past last audio"
        );
        assert_eq!(
            rw.monotonic_corrections(),
            0,
            "offset formula alone must suffice"
        );
    }

    #[test]
    fn add_delay_jump_back_keeps_both_tracks_monotonic() {
        let mut rw = Rewriter::new(16, 21);
        rw.splice(Some(0), Some(0), None);
        // Play forward to src ~2000.
        for d in (0..=2000).step_by(500) {
            rw.rewrite(Track::Video, d, 0);
            rw.rewrite(Track::Audio, d, 0);
        }
        let last_v = rw.rewrite(Track::Video, 2000, 0).dts;
        let last_a = rw.rewrite(Track::Audio, 2000, 0).dts;
        // Add delay: jump the source back to 200 (replay).
        rw.splice(Some(200), Some(200), None);
        let v = rw.rewrite(Track::Video, 200, 0).dts;
        let a = rw.rewrite(Track::Audio, 200, 0).dts;
        assert!(
            v > last_v && a > last_a,
            "jump-back must not rewind output time"
        );
    }

    #[test]
    fn remove_jump_forward_is_gapless_and_forward() {
        let mut rw = Rewriter::new(16, 21);
        rw.splice(Some(0), Some(0), None);
        let last_v = rw.rewrite(Track::Video, 1000, 0).dts; // 1000
                                                            // Remove delay: jump the source forward to 9000 (drop content).
        rw.splice(Some(9000), None, None);
        let v = rw.rewrite(Track::Video, 9000, 0).dts;
        // Output stays continuous (no forward jump/gap in the egress timeline)…
        assert_eq!(v, last_v + 16, "hard-cut is gapless in output DTS");
    }

    #[test]
    fn residual_carry_accumulates() {
        let mut r = ResidualCarry::new();
        assert_eq!(r.add(7), 7);
        assert_eq!(r.add(9), 16);
        assert_eq!(r.total_ms(), 16);
    }

    /// Deterministic stress: many random splices (jumps back and forward) with
    /// interleaved packets must keep **per-track output DTS strictly increasing** and
    /// never fire the defensive clamp, because audio is always snapped not-after video.
    #[test]
    fn many_random_splices_stay_strictly_monotonic() {
        let mut state: u64 = 0xDEAD_BEEF_1234_5678;
        let mut rng = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut rw = Rewriter::new(16, 21);
        let mut prev = [i64::MIN, i64::MIN];
        rw.splice(Some(0), Some(0), None);
        let mut src: i64 = 0;
        for _ in 0..2000 {
            // Emit a short run of interleaved packets within the segment.
            let run = 1 + (rng() % 6) as i64;
            for _ in 0..run {
                let cts = ((rng() % 40) as i32) - 20;
                let v = rw.rewrite(Track::Video, src, cts);
                assert!(v.dts > prev[0], "video dts must strictly increase");
                assert_eq!(v.pts - v.dts, cts as i64, "CTS must survive every splice");
                prev[0] = v.dts;
                let a = rw.rewrite(Track::Audio, src, 0);
                assert!(a.dts > prev[1], "audio dts must strictly increase");
                prev[1] = a.dts;
                src += 16 + (rng() % 8) as i64;
            }
            // Jump somewhere (back = add delay, forward = remove). Audio snapped
            // not-after the video target.
            let jump = (rng() % 40_000) as i64 - 20_000;
            let vtarget = (src + jump).max(0);
            let atarget = vtarget - (rng() % 22) as i64; // ≤ vtarget (nearest-not-after)
            rw.splice(Some(vtarget), Some(atarget), None);
            src = vtarget;
        }
        assert_eq!(
            rw.monotonic_corrections(),
            0,
            "a correct max-offset never needs the defensive clamp"
        );
        assert!(rw.splices() > 2000);
    }
}
