//! The Health screen's event history.
//!
//! Every counter the relay exposes is either instantaneous or cumulative-since-start, which
//! answers *"were there drops?"* but never the question that actually matters: **when**.
//! Twelve dropped packets in one burst during a network blip is nothing; twelve spread
//! evenly across an hour is a destination that is failing. A running total cannot tell those
//! apart, so this module keeps a bounded list of *changes*.
//!
//! Records changes observed on a one-second sample. Brief transitions between ticks may
//! be missed, and timestamps are observation times, not exact incident start times.
//!
//! **Fed off its own clock**, not the panel's poll: [`crate::run_health_watch`] ticks
//! independently of the webview, so minimising the window does not punch a hole in the
//! history.
//!
//! Nothing here can touch the broadcast. It observes snapshots that have already been taken
//! and appends to a `VecDeque`; there is no path from this module back into the relay.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use streamshift_core::delay::CATCH_UP_CEILING_MS;

/// How many events are retained. The screen shows what fits in its pane and says how many
/// it is showing, so this bound is about memory, not layout.
pub const MAX_EVENTS: usize = 64;

/// Two drops on the same destination inside this window are folded into one entry rather
/// than appended separately. A queue overflow is bursty by nature - a few seconds of a slow
/// destination can drop hundreds of packets - and without this a single burst would evict
/// the entire history it is supposed to sit inside.
const COALESCE_MS: i64 = 30_000;

/// Smallest tick-to-tick move in the measured delay that counts as a delay change. A real
/// change is a splice, which moves the delay by about a keyframe interval in one step.
/// Pacing wobbles by a frame and drift correction moves the delay by at most 2 ms a second
/// (it is how a timing reset's added delay fades), so rounding alone would log a change
/// whenever either crossed a half second.
const DELAY_STEP_MS: i64 = 1_000;

/// Event kinds. Kept as fixed strings so the panel can style them without parsing prose,
/// and so a test can assert the set the UI knows about is the set that can be produced.
pub mod kind {
    /// A destination started publishing.
    pub const UP: &str = "up";
    /// A destination stopped publishing (retrying, failed, or ended).
    pub const DOWN: &str = "down";
    /// Packets were dropped to a destination because its send queue overflowed.
    pub const DROP: &str = "drop";
    /// Eviction forced a hard cut - a visible discontinuity for viewers.
    pub const CUT: &str = "cut";
    /// The delay changed, which splices the stream and is visible to viewers.
    pub const DELAY: &str = "delay";
    /// A destination fell too far behind and skipped ahead to a keyframe.
    pub const SKIP: &str = "skip";
    /// Output fell too far behind its schedule and restarted from there, adding delay.
    pub const RESET: &str = "reset";
}

/// One thing worth remembering, in the user's terms.
///
/// Carries no URL, no key and no token - it is built from a [`TargetSnapshot`] that has
/// already had those projected away, and `subject` is a destination's display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HealthEvent {
    pub destination_id: String,
    /// Numeric source of truth for coalescing (packets for a drop, skips for a skip);
    /// display wording is never parsed.
    pub count: u64,
    /// Unix milliseconds. Sent raw so the panel can render it in the user's own locale and
    /// timezone rather than a format chosen here.
    pub at_ms: i64,
    pub kind: &'static str,
    /// The destination this concerns, or empty for a relay-wide event.
    pub subject: String,
    /// What happened, as an English template the panel translates; `{name}` takes the
    /// value of that name from `fields`. Never an error type.
    pub detail: &'static str,
    pub fields: BTreeMap<&'static str, String>,
}

fn fields<const N: usize>(pairs: [(&'static str, String); N]) -> BTreeMap<&'static str, String> {
    BTreeMap::from(pairs)
}

/// What the previous tick saw, so the next one can tell what changed.
#[derive(Debug, Clone, Default, PartialEq)]
struct Observed {
    relay: RelayObservation,
    /// `(id, state, dropped, catch_up_skips)` per destination, in the pool's order.
    dests: Vec<(String, String, u64, u64)>,
}

/// The relay-wide counters one tick observes. `forced_cuts` and the timing resets are
/// cumulative for the broadcast; `delay_ms` is a level.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RelayObservation {
    pub forced_cuts: u64,
    pub delay_ms: i64,
    pub timing_resets: u64,
    pub timing_reset_ms: u64,
    /// Viewers are getting video, so a delay change is one they see.
    pub output_started: bool,
    pub chosen_ms: i64,
    /// The delay this broadcast was lowered to because its bitrate leaves no room.
    pub lowered_to_ms: Option<i64>,
}

/// A bounded history of quality events, newest last.
#[derive(Debug, Default)]
pub struct HealthLog {
    broadcast_id: Option<u64>,
    events: VecDeque<HealthEvent>,
    /// `None` until the first observation. The first tick establishes a baseline and emits
    /// nothing: every counter would otherwise read as having just jumped from zero.
    seen: Option<Observed>,
    /// Outputs that have been live in this broadcast, so a first start is not a recovery.
    been_live: HashSet<String>,
}

/// The subset of a destination snapshot this module needs. Taking a plain tuple rather than
/// the relay type keeps the app's history testable without constructing a live pool.
pub struct DestObservation {
    pub id: String,
    pub name: String,
    pub state: String,
    pub dropped: u64,
    pub catch_up_skips: u64,
}

/// Whether an output in this state is failing while Mora is on air. "error" is a managed TikTok
/// room that never opened; the relay itself reports "retrying" and "stalled".
pub fn output_down(state: &str) -> bool {
    matches!(state, "retrying" | "stalled" | "error")
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl HealthLog {
    /// Align both the sampler and history reads to the accepted OBS generation. Keep the
    /// finished record until another publisher is accepted, including across relay restarts.
    pub fn align_broadcast(&mut self, id: u64, broadcasting: bool) -> bool {
        if self
            .broadcast_id
            .is_some_and(|current| id != 0 && id < current)
        {
            return false;
        }
        if id != 0 && self.broadcast_id != Some(id) {
            self.clear();
            self.broadcast_id = Some(id);
        }
        if !broadcasting {
            self.end_session();
        }
        id != 0 && broadcasting
    }
    /// Newest first, which is the order the screen reads in.
    pub fn events(&self) -> Vec<HealthEvent> {
        self.events.iter().rev().cloned().collect()
    }

    /// Forget everything. Called when a **new** broadcast starts, so one session's history is
    /// never read as belonging to the next.
    pub fn clear(&mut self) {
        self.events.clear();
        self.been_live.clear();
        self.seen = None;
    }

    /// Drop the baseline but **keep the events**. Called when a broadcast ends.
    ///
    /// The record has to outlive the broadcast: "it glitched near the end, what happened?" is
    /// asked *after* stopping, and wiping the log on stop would delete the answer at exactly
    /// the moment it is wanted. Every entry carries its own timestamp, so a finished session
    /// reads perfectly well beside a "Not broadcasting" verdict.
    ///
    /// The baseline still goes, or the next broadcast would diff its first tick against a
    /// dead session and report a pile of transitions that never happened.
    pub fn end_session(&mut self) {
        self.seen = None;
    }

    fn push(&mut self, ev: HealthEvent) {
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    /// Compare this tick against the last and record what changed.
    ///
    /// The cumulative counters - forced cuts, timing resets, each destination's drops and
    /// skips - are events only when they increase. Destination `state` is a level, so only
    /// transitions are.
    pub fn observe(&mut self, at_ms: i64, relay: RelayObservation, dests: &[DestObservation]) {
        let RelayObservation {
            forced_cuts,
            delay_ms,
            timing_resets,
            timing_reset_ms,
            output_started: _,
            chosen_ms,
            lowered_to_ms,
        } = relay;
        let now = Observed {
            relay,
            dests: dests
                .iter()
                .map(|d| (d.id.clone(), d.state.clone(), d.dropped, d.catch_up_skips))
                .collect(),
        };

        // Only outputs that were live before this tick can come back.
        let recovered: Vec<bool> = dests
            .iter()
            .map(|d| d.state == "live" && !self.been_live.insert(d.id.clone()))
            .collect();

        let Some(prev) = self.seen.take() else {
            // First observation of a session: baseline only. Emitting here would report
            // every counter as having jumped from zero the moment the relay started.
            self.seen = Some(now);
            return;
        };

        let prev_relay = prev.relay;
        if forced_cuts > prev_relay.forced_cuts {
            let n = forced_cuts - prev_relay.forced_cuts;
            self.push(HealthEvent {
                destination_id: String::new(),
                count: 0,
                at_ms,
                kind: kind::CUT,
                subject: String::new(),
                detail: if n == 1 {
                    "The delay ran out of room and jumped forward. Viewers saw a jump."
                } else {
                    "The delay ran out of room and jumped forward {count} times. Viewers saw a jump."
                },
                fields: fields([("count", n.to_string())]),
            });
        }

        // Say why once per chosen delay: a climbing bitrate can lower it in several steps, and
        // each step viewers saw is a delay entry below.
        if lowered_to_ms.is_some()
            && (prev_relay.lowered_to_ms.is_none() || prev_relay.chosen_ms != chosen_ms)
        {
            self.push(HealthEvent {
                destination_id: String::new(),
                count: 0,
                at_ms,
                kind: kind::CUT,
                subject: String::new(),
                detail: "Your bitrate is too high for a {seconds} s delay, so Mora lowered it for this stream.",
                fields: fields([("seconds", (chosen_ms / 1000).to_string())]),
            });
        }

        if timing_resets > prev_relay.timing_resets {
            let added = timing_reset_ms.saturating_sub(prev_relay.timing_reset_ms);
            let secs = (added as f64 / 1000.0).round().max(1.0) as i64;
            self.push(HealthEvent {
                destination_id: String::new(),
                count: timing_resets - prev_relay.timing_resets,
                at_ms,
                kind: kind::RESET,
                subject: String::new(),
                detail: "Mora fell {seconds} s behind and restarted its timing, so viewers are {seconds} s further behind. Mora takes it back slowly, about 7 s an hour at most, or at once if you set the delay again.",
                fields: fields([("seconds", secs.to_string())]),
            });
        }

        // A timing reset raises the delay by itself; that is reported above, not as a change.
        let reset_ms = timing_reset_ms.saturating_sub(prev_relay.timing_reset_ms) as i64;
        let prev_delay_ms = prev_relay.delay_ms + reset_ms;
        if prev_relay.output_started && (delay_ms - prev_delay_ms).abs() >= DELAY_STEP_MS {
            let from = (prev_delay_ms as f64 / 1000.0).round() as i64;
            let to = (delay_ms as f64 / 1000.0).round() as i64;
            if from != to {
                self.push(HealthEvent {
                    destination_id: String::new(),
                    count: 0,
                    at_ms,
                    kind: kind::DELAY,
                    subject: String::new(),
                    detail: if to > from {
                        "Delay {from} s → {to} s. Viewers replayed {seconds} s."
                    } else {
                        "Delay {from} s → {to} s. Viewers skipped {seconds} s."
                    },
                    fields: fields([
                        ("from", from.to_string()),
                        ("to", to.to_string()),
                        ("seconds", (to - from).abs().to_string()),
                    ]),
                });
            }
        }

        for (d, recovered) in dests.iter().zip(recovered) {
            let was = prev.dests.iter().find(|(id, _, _, _)| *id == d.id);
            if let Some((_, prev_state, prev_dropped, prev_skips)) = was {
                if *prev_state != d.state {
                    if recovered {
                        self.push(HealthEvent {
                            destination_id: d.id.clone(),
                            count: 0,
                            at_ms,
                            kind: kind::UP,
                            subject: d.name.clone(),
                            detail: "Streaming again.",
                            fields: BTreeMap::new(),
                        });
                    } else if prev_state == "live" {
                        self.push(HealthEvent {
                            destination_id: d.id.clone(),
                            count: 0,
                            at_ms,
                            kind: kind::DOWN,
                            subject: d.name.clone(),
                            detail: match d.state.as_str() {
                                "retrying" => "Disconnected. Reconnecting.",
                                "stalled" => "Not responding. No video is getting through.",
                                "off" => "Switched off.",
                                _ => "Stopped ({state}).",
                            },
                            fields: fields([("state", d.state.clone())]),
                        });
                    }
                }
                if d.dropped > *prev_dropped {
                    self.record(at_ms, kind::DROP, &d.id, &d.name, d.dropped - prev_dropped);
                }
                if d.catch_up_skips > *prev_skips {
                    let n = d.catch_up_skips - prev_skips;
                    self.record(at_ms, kind::SKIP, &d.id, &d.name, n);
                }
            }
        }

        self.seen = Some(now);
    }

    /// Append a destination's drops or skips, or fold them into a recent entry of the same
    /// kind for the same destination.
    fn record(&mut self, at_ms: i64, kind: &'static str, id: &str, name: &str, n: u64) {
        let detail = |total: u64| match kind {
            kind::SKIP if total == 1 => {
                "Fell more than {seconds} s behind and skipped ahead. Viewers saw a jump."
            }
            kind::SKIP => "Skipped ahead {count} times. This output cannot keep up.",
            _ => "{count} packets dropped. This output cannot keep up.",
        };
        let values = |total: u64| {
            fields([
                ("count", total.to_string()),
                ("seconds", (CATCH_UP_CEILING_MS / 1000).to_string()),
            ])
        };
        let recent = self
            .events
            .back_mut()
            .filter(|e| e.kind == kind && e.destination_id == id && at_ms - e.at_ms <= COALESCE_MS);
        if let Some(e) = recent {
            let total = e.count.saturating_add(n);
            e.count = total;
            e.subject = name.to_string();
            e.at_ms = at_ms;
            e.detail = detail(total);
            e.fields = values(total);
            return;
        }
        self.push(HealthEvent {
            destination_id: id.to_string(),
            count: n,
            at_ms,
            kind,
            subject: name.to_string(),
            detail: detail(n),
            fields: values(n),
        });
    }
}

// unit: health ticks timed by the test; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;

    /// The event as the English panel shows it.
    fn said(event: &HealthEvent) -> String {
        event
            .fields
            .iter()
            .fold(event.detail.to_owned(), |text, (name, value)| {
                text.replace(&format!("{{{name}}}"), value)
            })
    }

    #[test]
    fn broadcast_generation_resets_history_even_when_stop_was_between_ticks() {
        let mut log = HealthLog::default();
        assert!(log.align_broadcast(10, true));
        log.observe(0, relay(0, 0), &[]);
        log.observe(1000, relay(1, 0), &[]);
        assert_eq!(log.events().len(), 1);
        assert!(!log.align_broadcast(10, false));
        assert_eq!(log.events().len(), 1, "retain the finished record");
        assert!(log.align_broadcast(12, true));
        assert!(log.events().is_empty());
        log.observe(2000, relay(0, 0), &[]);
        assert!(
            !log.align_broadcast(10, true),
            "late samples cannot restore old history"
        );
        assert!(
            log.align_broadcast(13, true),
            "stop need not have been sampled"
        );
        assert!(log.seen.is_none());
    }

    #[test]
    fn renames_preserve_numeric_drop_history_and_replacements_do_not_inherit_it() {
        let mut log = HealthLog::default();
        let mut observation = dest("Twitch", "live", 0);
        log.observe(0, relay(0, 0), &[observation]);
        observation = dest("Twitch", "live", 8);
        log.observe(1000, relay(0, 0), &[observation]);
        log.events.back_mut().unwrap().detail = "Completely different wording";
        observation = dest("Twitch", "live", 12);
        observation.name = "Renamed".into();
        log.observe(2000, relay(0, 0), &[observation]);
        assert_eq!(log.events().len(), 1);
        assert_eq!(log.events()[0].count, 12);
        assert_eq!(log.events()[0].subject, "Renamed");
        // Same label, newly created identity: a fresh baseline and a distinct next incident.
        let mut replacement = dest("Renamed", "live", 0);
        replacement.id = "new-id".into();
        log.observe(3000, relay(0, 0), &[replacement]);
        let mut replacement = dest("Renamed", "live", 3);
        replacement.id = "new-id".into();
        log.observe(4000, relay(0, 0), &[replacement]);
        assert_eq!(log.events().len(), 2);
        assert_eq!(log.events()[0].count, 3);
        assert_eq!(log.events()[1].count, 12);
    }

    #[test]
    fn swapped_names_keep_each_destinations_own_drop_evidence() {
        let mut log = HealthLog::default();
        let mut a = dest("A", "live", 0);
        let mut b = dest("B", "live", 0);
        log.observe(0, relay(0, 0), &[a, b]);
        a = dest("A", "live", 9);
        b = dest("B", "live", 2);
        a.name = "B".into();
        b.name = "A".into();
        log.observe(1000, relay(0, 0), &[a, b]);
        let events = log.events();
        let a = events
            .iter()
            .find(|event| event.destination_id == "A")
            .unwrap();
        let b = events
            .iter()
            .find(|event| event.destination_id == "B")
            .unwrap();
        assert_eq!((a.subject.as_str(), a.count), ("B", 9));
        assert_eq!((b.subject.as_str(), b.count), ("A", 2));
    }

    fn dest(name: &str, state: &str, dropped: u64) -> DestObservation {
        DestObservation {
            id: name.into(),
            name: name.into(),
            state: state.into(),
            dropped,
            catch_up_skips: 0,
        }
    }

    fn relay(forced_cuts: u64, delay_ms: i64) -> RelayObservation {
        RelayObservation {
            forced_cuts,
            delay_ms,
            output_started: true,
            ..RelayObservation::default()
        }
    }

    /// The first tick of a session must be silent. Without a baseline every cumulative
    /// counter reads as having just jumped from zero, so a freshly-started relay would
    /// open its history with a list of things that never happened.
    #[test]
    fn the_first_observation_only_establishes_a_baseline() {
        let mut log = HealthLog::default();
        log.observe(1_000, relay(3, 120_000), &[dest("Twitch", "live", 9)]);
        assert!(
            log.events().is_empty(),
            "the first tick must emit nothing: {:?}",
            log.events()
        );
    }

    #[test]
    fn a_destination_going_down_and_back_up_is_two_events() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[dest("Twitch", "retrying", 0)]);
        log.observe(2_000, relay(0, 0), &[dest("Twitch", "live", 0)]);

        let ev = log.events(); // newest first
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].kind, kind::UP);
        assert_eq!(ev[1].kind, kind::DOWN);
        assert_eq!(ev[1].subject, "Twitch");
        assert!(
            said(&ev[1]).contains("Reconnecting"),
            "a down event must say what happens next: {}",
            said(&ev[1])
        );
    }

    #[test]
    fn starting_a_stream_with_a_delay_is_not_a_recovery_or_a_replay() {
        let mut log = HealthLog::default();
        let filling = |delay_ms, output_started| RelayObservation {
            output_started,
            ..relay(0, delay_ms)
        };
        log.observe(0, filling(0, false), &[dest("Twitch", "connecting", 0)]);
        log.observe(30_000, filling(30_000, true), &[dest("Twitch", "live", 0)]);
        assert!(log.events().is_empty(), "{:?}", log.events());
        log.observe(
            31_000,
            filling(30_000, true),
            &[dest("Twitch", "retrying", 0)],
        );
        log.observe(32_000, filling(30_000, true), &[dest("Twitch", "live", 0)]);
        assert_eq!(log.events()[0].kind, kind::UP);
        assert_eq!(log.events().len(), 2);
    }

    #[test]
    fn a_stall_and_its_reconnects_read_as_one_outage() {
        let mut log = HealthLog::default();
        for (at, state) in [
            (0, "live"),
            (4_000, "stalled"),
            (12_000, "retrying"),
            (16_000, "stalled"),
            (24_000, "retrying"),
            (40_000, "live"),
        ] {
            log.observe(at, relay(0, 0), &[dest("Twitch", state, 0)]);
        }
        let ev = log.events();
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev[1].kind, kind::DOWN);
        assert!(said(&ev[1]).contains("Not responding"));
        assert_eq!(ev[0].kind, kind::UP);
    }

    #[test]
    fn a_lowered_delay_says_why_once_per_chosen_delay() {
        let mut log = HealthLog::default();
        let at = |chosen_ms, lowered_to_ms| RelayObservation {
            chosen_ms,
            lowered_to_ms,
            ..relay(0, 90_000)
        };
        for (chosen, lowered) in [
            (120_000, None),
            (120_000, Some(90_000)),
            (120_000, Some(88_000)),
            (100_000, Some(88_000)),
            (88_000, None),
        ] {
            log.observe(0, at(chosen, lowered), &[]);
        }
        let ev = log.events();
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert!(said(&ev[1]).contains("120 s delay"));
        assert!(said(&ev[0]).contains("100 s delay"));
    }

    #[test]
    fn samples_cannot_claim_to_record_between_tick_transitions() {
        let mut log = HealthLog::default();
        log.observe(1000, relay(0, 0), &[dest("Twitch", "live", 0)]);
        // A down/up incident between these samples is invisible to a sampled history.
        log.observe(2000, relay(0, 0), &[dest("Twitch", "live", 0)]);
        assert!(log.events().is_empty());
        log.observe(3000, relay(0, 0), &[dest("Twitch", "retrying", 0)]);
        log.observe(4000, relay(0, 0), &[dest("Twitch", "live", 0)]);
        assert_eq!(log.events().len(), 2);
        assert_eq!(log.events()[0].at_ms, 4000);
        assert_eq!(log.events()[1].at_ms, 3000);
    }

    /// One destination failing must not produce events for the others - the whole point of
    /// per-destination isolation is that they are independent.
    #[test]
    fn one_destination_failing_says_nothing_about_the_others() {
        let mut log = HealthLog::default();
        let live = || {
            vec![
                dest("Twitch", "live", 0),
                dest("YouTube", "live", 0),
                dest("TikTok", "live", 0),
            ]
        };
        log.observe(0, relay(0, 0), &live());
        let mut one_down = live();
        one_down[1].state = "retrying".into();
        log.observe(1_000, relay(0, 0), &one_down);

        let ev = log.events();
        assert_eq!(ev.len(), 1, "only the failing destination is an event");
        assert_eq!(ev[0].subject, "YouTube");
    }

    /// A queue overflow drops packets in bursts. Appending one entry per tick would evict
    /// the whole history inside a few seconds, so drops on one destination coalesce.
    #[test]
    fn a_drop_burst_folds_into_one_entry_that_totals_it() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[dest("Twitch", "live", 40)]);
        log.observe(2_000, relay(0, 0), &[dest("Twitch", "live", 90)]);
        log.observe(3_000, relay(0, 0), &[dest("Twitch", "live", 300)]);

        let ev = log.events();
        assert_eq!(ev.len(), 1, "one burst is one entry: {ev:?}");
        assert!(
            said(&ev[0]).starts_with("300 "),
            "the entry must total the whole burst, not the last tick: {}",
            said(&ev[0])
        );
    }

    /// Two bursts far apart are two separate problems and must not be merged, or a
    /// destination that fails hourly reads as a single old event.
    #[test]
    fn drops_far_apart_stay_separate_entries() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[dest("Twitch", "live", 5)]);
        log.observe(
            1_000 + COALESCE_MS + 1,
            relay(0, 0),
            &[dest("Twitch", "live", 9)],
        );
        assert_eq!(log.events().len(), 2);
    }

    #[test]
    fn adding_delay_records_that_viewers_replayed_it() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[]);
        log.observe(1_000, relay(0, 120_000), &[]);
        let ev = log.events();
        assert_eq!(ev[0].kind, kind::DELAY);
        assert!(
            said(&ev[0]).contains("replayed 120 s"),
            "adding delay replays; the copy must say so: {}",
            said(&ev[0])
        );
    }

    #[test]
    fn removing_delay_records_that_viewers_skipped_it() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 120_000), &[]);
        log.observe(1_000, relay(0, 0), &[]);
        assert!(
            said(&log.events()[0]).contains("skipped 120 s"),
            "removing delay drops content; never claim otherwise"
        );
    }

    /// The engine's delay wobbles by a few ms as it paces. That is not a delay change and
    /// must not fill the history with entries the user did not cause.
    #[test]
    fn sub_second_delay_wobble_is_not_an_event() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 120_000), &[]);
        log.observe(1_000, relay(0, 120_140), &[]);
        log.observe(2_000, relay(0, 119_880), &[]);
        assert!(log.events().is_empty(), "{:?}", log.events());
    }

    /// After a timing reset, drift correction takes the added delay back a few ms at a time,
    /// and pacing jitters by a frame. Crossing a half second either way is not a change.
    #[test]
    fn slow_drift_or_jitter_across_a_half_second_is_not_an_event() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 13_502), &[]);
        log.observe(1_000, relay(0, 13_499), &[]);
        log.observe(2_000, relay(0, 13_520), &[]);
        log.observe(3_000, relay(0, 13_480), &[]);
        assert!(log.events().is_empty(), "{:?}", log.events());
    }

    #[test]
    fn a_forced_cut_is_reported_as_something_viewers_saw() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[]);
        log.observe(1_000, relay(1, 0), &[]);
        let ev = log.events();
        assert_eq!(ev[0].kind, kind::CUT);
        assert!(said(&ev[0]).contains("Viewers saw"), "{}", said(&ev[0]));
    }

    #[test]
    fn the_log_is_bounded_and_keeps_the_newest() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[]);
        for i in 1..=(MAX_EVENTS as i64 + 20) {
            // Alternating delay values, each a whole second apart, so every tick is an event.
            log.observe(
                i * 1_000,
                relay(0, if i % 2 == 0 { 1_000 } else { 2_000 }),
                &[],
            );
        }
        let ev = log.events();
        assert_eq!(ev.len(), MAX_EVENTS, "the ring must stay bounded");
        assert_eq!(
            ev[0].at_ms,
            (MAX_EVENTS as i64 + 20) * 1_000,
            "newest first, and the newest must survive"
        );
    }

    /// Starting a broadcast must not inherit the previous session's history.
    #[test]
    fn clearing_drops_the_baseline_too() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[dest("Twitch", "retrying", 0)]);
        assert_eq!(log.events().len(), 1);
        log.clear();
        // If the baseline survived, this tick would report a transition back to live.
        log.observe(2_000, relay(0, 0), &[dest("Twitch", "live", 0)]);
        assert!(log.events().is_empty(), "{:?}", log.events());
    }

    /// The record has to outlive the broadcast: someone asks "what happened near the end?"
    /// *after* stopping, so ending a session must keep the entries.
    #[test]
    fn ending_a_session_keeps_the_events_and_only_drops_the_baseline() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[dest("Twitch", "retrying", 0)]);
        assert_eq!(log.events().len(), 1);

        log.end_session();
        assert_eq!(
            log.events().len(),
            1,
            "the finished session's record must survive the stop that ends it"
        );
        // The baseline is gone, so the next broadcast's first tick reports nothing rather than
        // diffing live-vs-retrying across two unrelated sessions.
        log.observe(2_000, relay(0, 0), &[dest("Twitch", "live", 0)]);
        assert_eq!(
            log.events().len(),
            1,
            "the first tick of the next session must not invent a transition: {:?}",
            log.events()
        );
    }

    /// A destination the user adds mid-broadcast has no previous state, so it must not
    /// generate a spurious transition on the tick it first appears.
    #[test]
    fn a_newly_added_destination_does_not_report_a_transition() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 0), &[dest("Twitch", "live", 0)]);
        log.observe(
            1_000,
            relay(0, 0),
            &[dest("Twitch", "live", 0), dest("YouTube", "live", 0)],
        );
        assert!(log.events().is_empty(), "{:?}", log.events());
    }

    /// A destination that skips ahead used to leave no trace: viewers saw a slideshow and
    /// Health read 0 dropped.
    #[test]
    fn a_catch_up_skip_is_reported_per_destination_and_bursts_fold() {
        let mut log = HealthLog::default();
        let skips = |n| DestObservation {
            catch_up_skips: n,
            ..dest("Twitch", "live", 0)
        };
        log.observe(0, relay(0, 0), &[skips(0), dest("YouTube", "live", 0)]);
        log.observe(1_000, relay(0, 0), &[skips(1), dest("YouTube", "live", 0)]);
        let ev = log.events();
        assert_eq!(ev.len(), 1, "only the skipping destination: {ev:?}");
        assert_eq!((ev[0].kind, ev[0].subject.as_str()), (kind::SKIP, "Twitch"));
        assert!(
            said(&ev[0]).contains("Viewers saw a jump"),
            "{}",
            said(&ev[0])
        );
        log.observe(2_000, relay(0, 0), &[skips(3), dest("YouTube", "live", 0)]);
        let ev = log.events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].count, 3);
        assert!(said(&ev[0]).contains("3 times"), "{}", said(&ev[0]));
    }

    /// A timing reset raises the delay without the user changing it. It is reported as what
    /// it is, with the added delay, and not also as a delay change the user made.
    #[test]
    fn a_timing_reset_says_how_much_delay_it_added_and_is_not_a_delay_change() {
        let mut log = HealthLog::default();
        log.observe(0, relay(0, 10_000), &[]);
        let reset = RelayObservation {
            delay_ms: 13_500,
            timing_resets: 1,
            timing_reset_ms: 3_500,
            ..relay(0, 0)
        };
        log.observe(1_000, reset, &[]);
        let ev = log.events();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, kind::RESET);
        assert!(
            said(&ev[0]).contains("4 s further behind"),
            "{}",
            said(&ev[0])
        );
        // A real change afterwards is still a delay event.
        log.observe(
            2_000,
            RelayObservation {
                delay_ms: 0,
                ..reset
            },
            &[],
        );
        assert_eq!(log.events()[0].kind, kind::DELAY);
        assert!(
            said(&log.events()[0]).contains("skipped 14 s"),
            "{}",
            said(&log.events()[0])
        );
    }
}
