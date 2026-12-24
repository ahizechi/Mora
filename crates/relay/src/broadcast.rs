//! Broadcast lifetime and cumulative evidence shared by the independent input engines.
//! Called under each input's admission gate; no lock here is held across I/O.
use crate::egress::{Losses, Orientation};
use crate::rtmp::{InputEnd, Snapshot};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}
fn index(input: Orientation) -> usize {
    if input == Orientation::Landscape {
        0
    } else {
        1
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Counters {
    pub cuts: u64,
    pub resets: u64,
    pub reset_ms: u64,
}
impl Counters {
    fn add(self, other: Self) -> Self {
        Self {
            cuts: self.cuts.saturating_add(other.cuts),
            resets: self.resets.saturating_add(other.resets),
            reset_ms: self.reset_ms.saturating_add(other.reset_ms),
        }
    }
    fn since(self, old: Self) -> Self {
        Self {
            cuts: self.cuts.saturating_sub(old.cuts),
            resets: self.resets.saturating_sub(old.resets),
            reset_ms: self.reset_ms.saturating_sub(old.reset_ms),
        }
    }
}
impl From<&streamshift_core::engine::Stats> for Counters {
    fn from(s: &streamshift_core::engine::Stats) -> Self {
        Self {
            cuts: s.forced_cuts,
            resets: s.timing_resets,
            reset_ms: s.timing_reset_ms,
        }
    }
}

#[derive(Default)]
pub(crate) struct Broadcast {
    id: u64,
    started: Option<Instant>,
    active: [bool; 2],
    generations: [Option<u64>; 2],
    last: [Counters; 2],
    total: Counters,
    per_input: [Counters; 2],
    retired_losses: Losses,
    input_drop_seq: u64,
    last_end: Option<InputEnd>,
    /// The limit the last delay change was given. An input that joins this show later has an
    /// empty ring, so it cannot tell that the other one has no room for the chosen delay.
    delay_limit_ms: Option<i64>,
}
impl Broadcast {
    pub fn limit_delay(&mut self, limit_ms: i64) {
        self.delay_limit_ms = Some(limit_ms);
    }
    /// The limit an input about to [`join`](Self::join) must keep; none when it starts a show.
    pub fn joining_delay_limit(&self) -> Option<i64> {
        self.delay_limit_ms.filter(|_| self.active.contains(&true))
    }
    pub fn join(&mut self, input: Orientation, generation: u64, old_losses: Losses) {
        let i = index(input);
        if !self.active.iter().any(|a| *a) {
            *self = Self {
                id: next_id(),
                started: Some(Instant::now()),
                ..Self::default()
            };
        } else if self.generations[i].is_some() {
            // This pool is about to reset, but its previous losses still belong to this show.
            self.retired_losses = self.retired_losses.add(old_losses);
        }
        self.generations[i] = Some(generation);
        self.last[i] = Counters::default();
        self.active[i] = true;
    }
    pub fn observe(&mut self, input: Orientation, generation: u64, counts: Counters) {
        let i = index(input);
        if self.generations[i] != Some(generation) {
            return;
        }
        let delta = counts.since(self.last[i]);
        self.total = self.total.add(delta);
        self.per_input[i] = self.per_input[i].add(delta);
        self.last[i] = counts;
    }
    pub fn input_ended(&mut self, end: InputEnd) {
        if end == InputEnd::Dropped {
            self.input_drop_seq = self.input_drop_seq.saturating_add(1);
        }
        self.last_end = Some(end);
    }
    pub fn finish(&mut self, input: Orientation, generation: u64, counts: Counters) {
        self.observe(input, generation, counts);
        self.active[index(input)] = false;
    }
    pub fn losses(&self, main: Losses, vertical: Losses) -> Losses {
        let mut sum = self.retired_losses;
        for (i, losses) in [main, vertical].into_iter().enumerate() {
            if self.generations[i].is_some() {
                sum = sum.add(losses);
            }
        }
        sum
    }
    pub fn input_quality(&self, input: Orientation, snapshot: &mut Snapshot) {
        let i = index(input);
        let counts = if self.generations[i] == Some(snapshot.broadcast_id) {
            self.per_input[i]
        } else {
            Counters::default()
        };
        snapshot.forced_cuts = counts.cuts;
        snapshot.timing_resets = counts.resets;
        snapshot.timing_reset_ms = counts.reset_ms;
    }
    pub fn project(&mut self, inputs: &[(Orientation, Snapshot)]) -> Snapshot {
        for (input, s) in inputs {
            self.observe(
                *input,
                s.broadcast_id,
                Counters {
                    cuts: s.forced_cuts,
                    resets: s.timing_resets,
                    reset_ms: s.timing_reset_ms,
                },
            );
        }
        let mut out = inputs
            .iter()
            .find(|(_, s)| s.broadcasting)
            .or_else(|| inputs.first())
            .map(|(_, s)| s.clone())
            .unwrap_or_default();
        out.broadcast_id = self.id;
        out.broadcasting = inputs.iter().any(|(_, s)| s.broadcasting);
        out.obs_connected = inputs.iter().any(|(_, s)| s.obs_connected);
        out.output_started = inputs
            .iter()
            .any(|(_, s)| s.broadcasting && s.output_started);
        out.elapsed_ms = if out.broadcasting {
            self.started.map_or(0, |t| t.elapsed().as_millis() as u64)
        } else {
            0
        };
        // Each input lowers its own delay; report the shortest one still running.
        out.lowered_to_ms = inputs.iter().filter_map(|(_, s)| s.lowered_to_ms).min();
        out.forced_cuts = self.total.cuts;
        out.timing_resets = self.total.resets;
        out.timing_reset_ms = self.total.reset_ms;
        out.input_drop_seq = self.input_drop_seq;
        out.last_input_end = self.last_end;
        out.buffered_bytes = inputs.iter().map(|(_, s)| s.buffered_bytes).sum();
        out.capacity_bytes = inputs.iter().map(|(_, s)| s.capacity_bytes).sum();
        let publishing: Vec<_> = inputs
            .iter()
            .filter(|(_, s)| s.obs_connected)
            .map(|(_, s)| s)
            .collect();
        if !publishing.is_empty() {
            out.achievable_max_delay_ms = publishing
                .iter()
                .map(|s| s.achievable_max_delay_ms)
                .min()
                .unwrap_or(0);
            out.input_bytes_per_sec = publishing
                .iter()
                .map(|s| s.input_bytes_per_sec)
                .max()
                .unwrap_or(0);
            out.observed_gop_ms = publishing
                .iter()
                .map(|s| s.observed_gop_ms)
                .max()
                .unwrap_or(0);
            out.last_video_age_ms = if publishing.iter().any(|s| s.last_video_age_ms.is_none()) {
                None
            } else {
                publishing.iter().filter_map(|s| s.last_video_age_ms).max()
            };
        }
        out.ending_in_ms = inputs
            .iter()
            .map(|(_, s)| s.ending_in_ms)
            .max()
            .unwrap_or(0);
        if inputs.iter().any(|(_, s)| s.conn == "live") {
            out.conn = "live";
        }
        out
    }
}

// unit: input drops and restarts injected at the relay seam, which cannot be triggered on demand.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_clean_end_cannot_hide_an_unobserved_dropped_input() {
        let mut broadcast = Broadcast::default();
        broadcast.join(Orientation::Landscape, 1, Losses::default());
        broadcast.join(Orientation::Vertical, 2, Losses::default());
        let inputs = [(Orientation::Landscape, Snapshot::default())];
        broadcast.input_ended(InputEnd::Dropped);
        broadcast.input_ended(InputEnd::Clean);
        let observed = broadcast.project(&inputs);
        assert_eq!(observed.last_input_end, Some(InputEnd::Clean));
        assert_eq!(
            observed.input_drop_seq, 1,
            "Retain abnormal input events independently of a later normal stop"
        );
        broadcast.input_ended(InputEnd::Dropped);
        assert_eq!(broadcast.project(&inputs).input_drop_seq, 2);
        broadcast.input_ended(InputEnd::Clean);
        assert_eq!(broadcast.project(&inputs).input_drop_seq, 2);
        broadcast.finish(Orientation::Landscape, 1, Counters::default());
        broadcast.finish(Orientation::Vertical, 2, Counters::default());
        broadcast.join(Orientation::Landscape, 3, Losses::default());
        assert_eq!(
            broadcast.project(&inputs).input_drop_seq,
            0,
            "A new show starts with no old input incident"
        );
    }

    #[test]
    fn a_vertical_reset_is_visible_even_while_landscape_stays_healthy() {
        let mut b = Broadcast::default();
        b.join(Orientation::Landscape, 10, Losses::default());
        b.join(Orientation::Vertical, 11, Losses::default());
        let inputs = [
            (
                Orientation::Landscape,
                Snapshot {
                    broadcast_id: 10,
                    broadcasting: true,
                    obs_connected: true,
                    conn: "live",
                    achievable_max_delay_ms: 180000,
                    input_bytes_per_sec: 750000,
                    last_video_age_ms: Some(10),
                    ..Snapshot::default()
                },
            ),
            (
                Orientation::Vertical,
                Snapshot {
                    broadcast_id: 11,
                    broadcasting: true,
                    obs_connected: true,
                    conn: "live",
                    forced_cuts: 1,
                    timing_resets: 2,
                    timing_reset_ms: 7200,
                    achievable_max_delay_ms: 90000,
                    input_bytes_per_sec: 1800000,
                    last_video_age_ms: Some(5500),
                    ..Snapshot::default()
                },
            ),
        ];
        let out = b.project(&inputs);
        assert_eq!(
            (out.forced_cuts, out.timing_resets, out.timing_reset_ms),
            (1, 2, 7200)
        );
        assert_eq!(
            (
                out.achievable_max_delay_ms,
                out.input_bytes_per_sec,
                out.last_video_age_ms
            ),
            (90000, 1800000, Some(5500))
        );
        let again = b.project(&inputs);
        assert_eq!(
            (again.forced_cuts, again.timing_resets),
            (1, 2),
            "polling must not double count"
        );
        let mut raw = Snapshot {
            broadcast_id: 11,
            ..Snapshot::default()
        };
        b.input_quality(Orientation::Vertical, &mut raw);
        assert_eq!(
            (raw.forced_cuts, raw.timing_resets),
            (1, 2),
            "retain quality evidence even after media buffers are released"
        );
    }

    #[test]
    fn counters_and_losses_survive_one_input_restarting_but_not_a_new_show() {
        let mut b = Broadcast::default();
        b.join(Orientation::Vertical, 1, Losses::default());
        b.join(Orientation::Landscape, 2, Losses::default());
        let id = b.id;
        b.observe(
            Orientation::Vertical,
            1,
            Counters {
                cuts: 2,
                resets: 1,
                reset_ms: 3500,
            },
        );
        b.finish(
            Orientation::Vertical,
            1,
            Counters {
                cuts: 3,
                resets: 2,
                reset_ms: 7000,
            },
        );
        b.join(
            Orientation::Vertical,
            3,
            Losses {
                dropped: 7,
                ..Losses::default()
            },
        );
        b.observe(
            Orientation::Vertical,
            3,
            Counters {
                cuts: 1,
                ..Counters::default()
            },
        );
        assert_eq!(
            (b.id, b.total.cuts, b.total.resets, b.total.reset_ms),
            (id, 4, 2, 7000)
        );
        assert_eq!(
            b.losses(
                Losses::default(),
                Losses {
                    dropped: 2,
                    ..Losses::default()
                }
            )
            .dropped,
            9
        );
        b.finish(
            Orientation::Vertical,
            3,
            Counters {
                cuts: 1,
                ..Counters::default()
            },
        );
        b.finish(Orientation::Landscape, 2, Counters::default());
        b.join(Orientation::Landscape, 4, Losses::default());
        // A stale inactive engine must not reintroduce the previous show's counters.
        let out = b.project(&[(
            Orientation::Vertical,
            Snapshot {
                broadcast_id: 3,
                forced_cuts: 1,
                ..Snapshot::default()
            },
        )]);
        assert_ne!(out.broadcast_id, id);
        assert_eq!((out.forced_cuts, out.timing_resets), (0, 0));
        assert_eq!(
            b.losses(
                Losses::default(),
                Losses {
                    dropped: 99,
                    ..Losses::default()
                }
            )
            .dropped,
            0
        );
    }
}
