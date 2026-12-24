//! Egress pacing and the drift corrector.
//!
//! The authoritative clock is **source-DTS-paced egress**: a packet with output DTS
//! `d` is released when the monotonic clock has advanced by `d − d0` since the anchor
//! `d0`. This makes egress advance at exactly 1× wall-clock and **never burst-flushes**.
//!
//! When the caller falls behind that schedule (the process was not scheduled for a while),
//! the schedule keeps its phase and the overdue packets are repaid at no more than
//! [`CATCH_UP_RATE_PPM`] - a few seconds of slightly-faster-than-real-time output instead of
//! a permanent shift. Re-basing the schedule to "now" instead would turn every scheduling
//! hiccup into extra viewer delay that nothing ever removes.
//!
//! Over a multi-hour stream the source crystal and the relay's monotonic clock differ
//! by a few ppm, which would let buffer occupancy slowly walk. The [`DriftCorrector`]
//! watches occupancy against the target delay and, only outside a deadband, nudges the
//! pace by a **capped ± ppm** - a fraction of a percent, imperceptible, no pitch/DSP.
//!
//! Both types take time as `i64` milliseconds so they are deterministic and unit
//! testable with an injected clock; the real loop feeds a monotonic `Instant`.

/// Fastest catch-up rate after falling behind, in parts per million of real time
/// (1,000,000 = 1×). Bounded so a stall is repaid within seconds without ever flushing a
/// buffered delay in a burst.
pub const CATCH_UP_RATE_PPM: i64 = 1_250_000;

/// Lateness beyond which catching up would take too long (4× the lateness at 1.25×). The
/// engine restarts its schedule and reports it; a destination writer skips to the next
/// keyframe instead.
pub const CATCH_UP_CEILING_MS: i64 = 3000;

/// Media that may leave together beyond the catch-up rate, in ms of catch-up schedule. It
/// lets one poll release everything that is due on the 1x schedule; after a stall it bounds
/// the opening burst to about this much media.
pub const CATCH_UP_BURST_MS: i64 = 50;

/// Rate bound that keeps catch-up at or below [`CATCH_UP_RATE_PPM`].
///
/// A virtual schedule (the generic cell-rate algorithm): each advancing packet is scheduled
/// its DTS step divided by the catch-up rate after the previous one, and may leave once the
/// clock is within [`CATCH_UP_BURST_MS`] of that point. The schedule never falls more than
/// that tolerance behind the clock, so idle time or a stall cannot be saved up and spent as a
/// burst. Interleaved packets at or below the highest DTS released (the other track) are due
/// at once and never count as backlog.
#[derive(Debug, Default, Clone, Copy)]
pub struct CatchUp {
    released: Option<Released>,
}

#[derive(Debug, Clone, Copy)]
struct Released {
    /// Monotonic ms of the last release.
    at: i64,
    /// Highest output DTS released.
    high: i64,
    /// Virtual release time of `high` on the catch-up schedule.
    scheduled: i64,
}

impl CatchUp {
    /// Highest output DTS released so far.
    pub fn high(&self) -> Option<i64> {
        self.released.map(|r| r.high)
    }

    /// Whether `out_dts` is at or below the highest DTS already released.
    pub fn already_reached(&self, out_dts: i64) -> bool {
        self.high().is_some_and(|high| out_dts <= high)
    }

    /// Virtual catch-up time of an advancing `out_dts`.
    fn scheduled(r: &Released, out_dts: i64) -> i64 {
        let step = ((out_dts - r.high) * 1_000_000 + CATCH_UP_RATE_PPM - 1) / CATCH_UP_RATE_PPM;
        r.scheduled + step
    }

    /// Earliest monotonic ms `out_dts` may leave under the rate bound, or `None` before the
    /// first release.
    pub fn earliest(&self, out_dts: i64) -> Option<i64> {
        let r = self.released?;
        if out_dts <= r.high {
            return Some(r.at);
        }
        Some(Self::scheduled(&r, out_dts) - CATCH_UP_BURST_MS)
    }

    /// Record a release at `now_ms`.
    pub fn release(&mut self, now_ms: i64, out_dts: i64) {
        self.released = Some(match self.released {
            None => Released {
                at: now_ms,
                high: out_dts,
                scheduled: now_ms,
            },
            Some(r) if out_dts <= r.high => Released { at: now_ms, ..r },
            Some(r) => Released {
                at: now_ms,
                high: out_dts,
                scheduled: Self::scheduled(&r, out_dts).max(now_ms),
            },
        });
    }

    /// Forget the rate state (a fresh start or a deliberate skip).
    pub fn clear(&mut self) {
        self.released = None;
    }
}

/// Paces egress off output DTS at 1× wall-clock, with a small rate slew and bounded catch-up.
#[derive(Debug)]
pub struct Pacer {
    /// `(monotonic_ms, out_dts_ns)` captured on the first packet after a reset. The DTS side
    /// is kept in nanoseconds so re-basing on a rate change is exact: rounding it to whole
    /// milliseconds lost up to 1 ms per change, which at one change per poll cancelled
    /// positive correction and slowed negative correction's output by ~20%.
    anchor: Option<(i64, i64)>,
    /// Rate correction in parts-per-million. `> 0` runs faster (releases earlier).
    rate_ppm: i64,
    max_ppm: i64,
    catch_up: CatchUp,
}

impl Pacer {
    /// `max_ppm` bounds how hard the drift corrector may slew the pace (e.g. 2000 =
    /// 0.2 %). The correction is clamped to `±max_ppm`.
    pub fn new(max_ppm: i64) -> Self {
        Pacer {
            anchor: None,
            rate_ppm: 0,
            max_ppm: max_ppm.max(0),
            catch_up: CatchUp::default(),
        }
    }

    /// Monotonic ms at which `out_dts` is due on the 1× schedule, ignoring the catch-up bound.
    fn nominal(&self, out_dts: i64) -> Option<i64> {
        self.anchor.map(|(time, anchor_ns)| {
            // elapsed = Δdts / (1 + ppm/1e6) = Δdts_ns / (1e6 + ppm), in ms.
            // ppm is small and bounded, so the denominator is always positive.
            time + (out_dts * 1_000_000 - anchor_ns).div_euclid(1_000_000 + self.rate_ppm)
        })
    }

    /// How far behind schedule `out_dts` is at `now_ms`. Packets at or below the highest DTS
    /// already released (interleaved audio/video) never count as backlog.
    pub fn lateness_ms(&self, now_ms: i64, out_dts: i64) -> i64 {
        if self.catch_up.already_reached(out_dts) {
            return 0;
        }
        self.nominal(out_dts).map_or(0, |due| (now_ms - due).max(0))
    }

    /// Drop the anchor. Call on (re)start or after a socket reconnect so pacing
    /// re-bases to the current clock rather than bursting to catch up.
    pub fn reset(&mut self) {
        self.anchor = None;
        self.catch_up.clear();
    }

    /// Give up on the backlog: `out_dts` becomes due at `now_ms` and the schedule continues at
    /// 1× from there. The caller decides when this is warranted (lateness beyond
    /// [`CATCH_UP_CEILING_MS`]) and reports it, because it permanently adds the lateness to
    /// the viewer delay.
    pub fn restart_at(&mut self, now_ms: i64, out_dts: i64) {
        self.anchor = Some((now_ms, out_dts * 1_000_000));
    }

    /// Set the current rate correction (from [`DriftCorrector`]), clamped to `±max_ppm`,
    /// at monotonic time `now_ms`. The change is **phase-continuous**: the anchor is
    /// re-based to the current scheduled point so the next packet's due time doesn't
    /// jump when the rate changes.
    pub fn set_correction_ppm(&mut self, ppm: i64, now_ms: i64) {
        let ppm = ppm.clamp(-self.max_ppm, self.max_ppm);
        if ppm == self.rate_ppm {
            return;
        }
        if let Some((anchor_mono, anchor_ns)) = self.anchor {
            // The out-DTS scheduled for `now_ms` under the OLD rate becomes the new anchor.
            // `elapsed_ms * (1e6 + ppm)` is that advance in nanoseconds, exactly.
            let elapsed = now_ms - anchor_mono;
            self.anchor = Some((now_ms, anchor_ns + elapsed * (1_000_000 + self.rate_ppm)));
        }
        self.rate_ppm = ppm;
    }

    /// Current rate correction in ppm.
    pub fn correction_ppm(&self) -> i64 {
        self.rate_ppm
    }

    /// Is the packet with output DTS `out_dts` due to be sent at monotonic time
    /// `now_ms`? The first call after a reset anchors here and returns `true` (the
    /// stream's first packet ships immediately).
    pub fn is_due(&mut self, now_ms: i64, out_dts: i64) -> bool {
        if self.catch_up.already_reached(out_dts) {
            return true;
        }
        if self.anchor.is_none() {
            self.anchor = Some((now_ms, out_dts * 1_000_000));
        }
        let due = self.due_at(out_dts).expect("anchor set");
        if now_ms < due {
            return false;
        }
        self.catch_up.release(now_ms, out_dts);
        true
    }

    /// Monotonic release deadline: the 1× schedule, but after falling behind no sooner than
    /// the catch-up bound allows.
    pub fn due_at(&self, out_dts: i64) -> Option<i64> {
        let nominal = self.nominal(out_dts)?;
        Some(match self.catch_up.earliest(out_dts) {
            Some(earliest) if self.catch_up.already_reached(out_dts) => earliest,
            Some(earliest) => nominal.max(earliest),
            None => nominal,
        })
    }
}

/// Proportional-with-deadband corrector: turns a buffer-occupancy error into a bounded
/// ppm pace correction.
#[derive(Debug, Clone, Copy)]
pub struct DriftCorrector {
    /// Desired occupancy (= the active delay) in ms.
    target_ms: i64,
    /// Deadband: no correction while `|occupancy − target| ≤ band` (e.g. half a GOP).
    band_ms: i64,
    /// Error span (beyond the band) over which the correction ramps to `max_ppm`.
    range_ms: i64,
    /// Maximum |correction| in ppm.
    max_ppm: i64,
}

impl DriftCorrector {
    pub fn new(target_ms: i64, band_ms: i64, range_ms: i64, max_ppm: i64) -> Self {
        DriftCorrector {
            target_ms,
            band_ms: band_ms.max(0),
            range_ms: range_ms.max(1),
            max_ppm: max_ppm.max(0),
        }
    }

    /// Update the target occupancy when the delay changes.
    pub fn set_target_ms(&mut self, target_ms: i64) {
        self.target_ms = target_ms;
    }

    /// Correction in ppm for a measured occupancy. Occupancy above target → positive
    /// (run faster, drain); below → negative (run slower, refill); inside the band → 0.
    pub fn correction_ppm(&self, measured_ms: i64) -> i64 {
        let err = measured_ms - self.target_ms;
        let mag = err.abs();
        if mag <= self.band_ms {
            return 0;
        }
        let over = mag - self.band_ms;
        let ppm = ((over * self.max_ppm) / self.range_ms).min(self.max_ppm);
        if err > 0 {
            ppm
        } else {
            -ppm
        }
    }
}

// unit: pacing under an injected clock.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaved_older_audio_never_moves_the_anchor() {
        let mut p = Pacer::new(0);
        assert!(p.is_due(0, 0));
        for t in (20..60_000).step_by(20) {
            assert!(p.is_due(t, t));
            assert!(p.is_due(t, t - 250));
            assert_eq!(p.due_at(t + 20), Some(t + 20));
        }
    }

    #[test]
    fn an_overdue_backlog_is_repaid_no_faster_than_the_catch_up_rate() {
        let mut pacer = Pacer::new(0);
        assert!(pacer.is_due(0, 0));
        // After a 3 s stall everything up to DTS 3000 is overdue at once.
        let mut next = 20;
        while pacer.is_due(3000, next) {
            next += 20;
        }
        let burst = next - 20;
        assert!(
            burst <= 20 + CATCH_UP_BURST_MS * CATCH_UP_RATE_PPM / 1_000_000,
            "a stall must not release its backlog in a burst: released up to {burst}"
        );
        // The next second of wall time releases at most 1.25 s of media.
        let held = next;
        for now in 3001..=4000 {
            while pacer.is_due(now, next) {
                next += 20;
            }
        }
        assert!(
            next - held <= 1_250 + 40,
            "released {} ms in 1 s",
            next - held
        );
        assert!(next - held >= 1_200, "the backlog must still be repaid");
    }

    #[test]
    fn a_stall_is_repaid_and_the_schedule_keeps_its_phase() {
        let mut p = Pacer::new(0);
        let mut released = Vec::new();
        let mut next = 0;
        for now in 0..=5_000 {
            // A 300 ms scheduling stall at t = 1000.
            if (1000..1300).contains(&now) {
                continue;
            }
            while p.is_due(now, next) {
                released.push((now, next));
                next += 20;
            }
        }
        // Over any window, no more than 1.25x its length plus the burst allowance.
        let allowance = (CATCH_UP_BURST_MS + 20) * CATCH_UP_RATE_PPM / 1_000_000;
        for (i, &(t0, d0)) in released.iter().enumerate() {
            for &(t1, d1) in &released[i + 1..] {
                assert!(
                    (d1 - d0) * 1_000_000 <= (t1 - t0) * CATCH_UP_RATE_PPM + allowance * 1_000_000,
                    "released faster than the catch-up rate: {:?}",
                    ((t0, d0), (t1, d1))
                );
            }
        }
        // 300 ms behind repays at +25%: back on the 1x schedule ~1.2 s after the stall.
        assert_eq!(p.lateness_ms(2_600, 2_600), 0);
        assert!(released.iter().all(|&(t, d)| t >= d), "never ahead of 1x");
        assert!(released
            .iter()
            .filter(|&&(t, _)| t >= 2_600)
            .all(|&(t, d)| t == d));
    }

    #[test]
    fn restarting_the_schedule_makes_the_late_packet_due_now() {
        let mut p = Pacer::new(0);
        assert!(p.is_due(0, 0));
        assert_eq!(p.lateness_ms(5_000, 20), 4_980);
        p.restart_at(5_000, 20);
        assert_eq!(p.lateness_ms(5_000, 20), 0);
        assert!(p.is_due(5_000, 20));
        assert_eq!(p.due_at(40), Some(5_020));
    }

    #[test]
    fn first_packet_ships_immediately_then_paces_at_1x() {
        let mut p = Pacer::new(2000);
        assert!(p.is_due(1000, 0), "first packet anchors and ships now");
        // 500 ms of out-DTS needs 500 ms of wall-clock at 1×.
        assert!(!p.is_due(1000 + 499, 500), "not yet due");
        assert!(p.is_due(1000 + 500, 500), "due at exactly 1×");
        assert!(p.is_due(1000 + 900, 500), "already past due");
    }

    #[test]
    fn no_burst_flush_far_ahead() {
        let mut p = Pacer::new(2000);
        p.is_due(0, 0);
        // A packet 10 s ahead in DTS is not due until ~10 s of wall-clock passes.
        assert!(!p.is_due(5_000, 10_000));
        assert!(p.is_due(10_000, 10_000));
    }

    #[test]
    fn positive_ppm_releases_earlier() {
        let mut p = Pacer::new(100_000);
        p.set_correction_ppm(100_000, 0); // +10 % for a visible effect
        p.is_due(0, 0);
        // At +10 %, 1000 ms of DTS needs ~909 ms of wall-clock.
        assert_eq!(p.due_at(1000), Some(909));
        assert!(!p.is_due(908, 1000));
        assert!(p.is_due(909, 1000));
    }

    #[test]
    fn negative_ppm_releases_later() {
        let mut p = Pacer::new(100_000);
        p.set_correction_ppm(-100_000, 0); // −10 %
        p.is_due(0, 0);
        // At −10 %, 1000 ms of DTS needs ~1111 ms.
        assert_eq!(p.due_at(1000), Some(1111));
    }

    #[test]
    fn rate_change_is_phase_continuous() {
        let mut p = Pacer::new(100_000);
        p.is_due(0, 0); // anchor (0, 0) at 0 ppm
        assert_eq!(p.due_at(1000), Some(1000));
        // Change the rate at the moment out_dts=1000 is the current point.
        p.set_correction_ppm(100_000, 1000);
        // No jump: out_dts 1000 is still due at 1000.
        assert_eq!(p.due_at(1000), Some(1000));
        // Beyond it, the new faster rate applies (next 1000 ms of DTS in ~909 ms).
        assert_eq!(p.due_at(2000), Some(1000 + 909));
    }

    #[test]
    fn a_correction_that_changes_every_poll_keeps_its_effect() {
        // The engine re-evaluates the correction on every 5 ms poll. Alternating between two
        // values must behave like their average, in both directions.
        for (lo, hi) in [(1_000, 1_500), (-1_000, -1_500)] {
            let mut p = Pacer::new(2000);
            p.is_due(0, 0);
            for (i, now) in (5..=10_000).step_by(5).enumerate() {
                p.set_correction_ppm(if i % 2 == 0 { lo } else { hi }, now);
            }
            let average = (lo + hi) / 2;
            let exact = 10_000 * 1_000_000 / (1_000_000 + average);
            let due = p.due_at(10_000).unwrap();
            assert!(
                (due - exact).abs() <= 2,
                "ppm {lo}/{hi}: due {due}, expected ~{exact}"
            );
        }
    }

    #[test]
    fn correction_is_clamped_to_max_ppm() {
        let mut p = Pacer::new(2000);
        p.set_correction_ppm(50_000, 0);
        assert_eq!(p.correction_ppm(), 2000);
        p.set_correction_ppm(-50_000, 0);
        assert_eq!(p.correction_ppm(), -2000);
    }

    #[test]
    fn reset_rebases_the_anchor() {
        let mut p = Pacer::new(2000);
        p.is_due(1000, 0);
        p.reset();
        // After reset the next packet re-anchors and ships immediately, regardless of DTS.
        assert!(p.is_due(9_999, 500_000));
    }

    #[test]
    fn catch_up_cannot_save_idle_time_for_a_burst() {
        let mut c = CatchUp::default();
        assert_eq!(c.earliest(0), None);
        c.release(0, 0);
        // A 20 ms step is scheduled 16 ms later at 1.25x, less the burst allowance.
        assert_eq!(c.earliest(20), Some(16 - CATCH_UP_BURST_MS));
        // A release after 500 ms idle restarts the schedule there, not from 0.
        c.release(500, 20);
        assert_eq!(c.earliest(40), Some(516 - CATCH_UP_BURST_MS));
        assert_eq!(
            c.earliest(0),
            Some(500),
            "an already reached DTS is due at once"
        );
        c.clear();
        assert_eq!(c.earliest(20), None);
    }

    #[test]
    fn corrector_deadband_and_sign() {
        // target 30 s, band 1 s, ramp over 3 s, max 2000 ppm.
        let c = DriftCorrector::new(30_000, 1_000, 3_000, 2_000);
        assert_eq!(c.correction_ppm(30_000), 0, "on target");
        assert_eq!(c.correction_ppm(30_800), 0, "within band");
        assert_eq!(c.correction_ppm(29_200), 0, "within band (below)");
        // Above target → positive (run faster to drain).
        assert!(c.correction_ppm(34_000) > 0);
        // Below target → negative (run slower to refill).
        assert!(c.correction_ppm(26_000) < 0);
    }

    #[test]
    fn corrector_saturates_at_max_ppm() {
        let c = DriftCorrector::new(30_000, 1_000, 3_000, 2_000);
        // Far above target saturates at +max.
        assert_eq!(c.correction_ppm(60_000), 2_000);
        assert_eq!(c.correction_ppm(0), -2_000);
        // At band+range the ramp reaches max exactly: err = 1000+3000 = 4000.
        assert_eq!(c.correction_ppm(34_000), 2_000);
    }

    #[test]
    fn corrector_and_pacer_drain_when_occupancy_high() {
        // End-to-end: occupancy above target → corrector +ppm → pacer runs faster.
        let c = DriftCorrector::new(30_000, 1_000, 3_000, 2_000);
        let mut p = Pacer::new(2_000);
        p.set_correction_ppm(c.correction_ppm(33_000), 0); // above target
        assert!(p.correction_ppm() > 0);
        p.is_due(0, 0);
        // 1_000_000 ms of DTS is released slightly sooner than 1_000_000 ms wall-clock.
        assert!(p.due_at(1_000_000).unwrap() < 1_000_000);
    }
}
