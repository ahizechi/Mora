//! One count-only record per completed broadcast. The rolling Health and chat windows are
//! deliberately not used: both can discard events before a long broadcast ends.
use crate::audience::ChatSummary;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

#[derive(Clone, Serialize, Deserialize)]
pub struct OutputSummary {
    pub name: String,
    pub live_ms: u64,
    pub off_air_ms: u64,
    pub drops: u64,
    pub queue_drops: u64,
    /// Times this output fell too far behind and skipped ahead to a keyframe. Absent from
    /// summaries saved before it was recorded.
    #[serde(default)]
    pub catch_up_skips: u64,
    /// Enabled during the broadcast but never reached the service.
    #[serde(default)]
    pub never_live: bool,
    /// When it was off air, as start and end times into the stream, for the timeline.
    #[serde(default)]
    pub off_air: Vec<(u64, u64)>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct StreamSummary {
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub duration_ms: u64,
    pub outputs: Vec<OutputSummary>,
    pub delay_changes: u64,
    pub forced_cuts: u64,
    /// Times output fell too far behind and restarted its timing, adding delay.
    #[serde(default)]
    pub timing_resets: u64,
    pub modal_delay_ms: i64,
    pub max_delay_ms: i64,
    /// Each delay and the time into the stream it was set, for the timeline. Empty in
    /// summaries saved before it was recorded.
    #[serde(default)]
    pub delays: Vec<(u64, i64)>,
    pub chat: ChatSummary,
}
#[derive(Clone)]
pub struct OutputSample {
    pub id: String,
    pub name: String,
    pub state: String,
    pub enabled: bool,
    pub dropped: u64,
    pub catch_up_skips: u64,
}
/// Marks kept for each timeline row. The totals beside it still count every one.
const TIMELINE_MARKS: usize = 64;

struct OutputAccum {
    summary: OutputSummary,
    enabled: bool,
    live: bool,
    down: bool,
    last_dropped: u64,
    last_catch_up_skips: u64,
    /// Off-air time counts only once the output has been live or has failed: a delayed
    /// start keeps every destination idle until shortly before output begins.
    started: bool,
    ever_enabled: bool,
    ever_live: bool,
}
pub(crate) struct StreamStart {
    pub wall_ms: i64,
    pub tick_ms: u64,
    pub elapsed_ms: u64,
}

struct Accumulator {
    broadcast_id: u64,
    started_at_ms: i64,
    elapsed_at_start_ms: u64,
    first_tick_ms: u64,
    last_tick_ms: u64,
    outputs: HashMap<String, OutputAccum>,
    order: Vec<String>,
    delay_durations: BTreeMap<i64, u64>,
    delay_ms: i64,
    delay_changes: u64,
    max_delay_ms: i64,
    delays: Vec<(u64, i64)>,
    forced_cuts: u64,
    last_forced_cuts: u64,
    timing_resets: u64,
    last_timing_resets: u64,
}
impl Accumulator {
    fn redact_names(&mut self, secrets: &[String]) {
        for output in self.outputs.values_mut() {
            output.summary.name = crate::scrub(output.summary.name.clone(), secrets);
        }
    }
    fn new(
        broadcast_id: u64,
        clock: StreamStart,
        delay_ms: i64,
        forced_cuts: u64,
        timing_resets: u64,
    ) -> Self {
        Self {
            broadcast_id,
            started_at_ms: clock.wall_ms,
            elapsed_at_start_ms: clock.elapsed_ms,
            first_tick_ms: clock.tick_ms,
            last_tick_ms: clock.tick_ms,
            outputs: HashMap::new(),
            order: Vec::new(),
            delay_durations: BTreeMap::new(),
            delay_ms,
            delay_changes: 0,
            max_delay_ms: delay_ms,
            delays: vec![(0, delay_ms)],
            forced_cuts,
            last_forced_cuts: forced_cuts,
            timing_resets: 0,
            last_timing_resets: timing_resets,
        }
    }
    /// How far into the stream the last tick was.
    fn position(&self) -> u64 {
        self.elapsed_at_start_ms
            .saturating_add(self.last_tick_ms - self.first_tick_ms)
    }
    fn advance(&mut self, tick_ms: u64) {
        let elapsed = tick_ms.saturating_sub(self.last_tick_ms);
        let from = self.position();
        let to = from.saturating_add(elapsed);
        *self.delay_durations.entry(self.delay_ms).or_default() += elapsed;
        for output in self.outputs.values_mut() {
            if !output.enabled {
                continue;
            }
            if output.live {
                output.summary.live_ms += elapsed;
            } else if output.started {
                output.summary.off_air_ms += elapsed;
                let marks = &mut output.summary.off_air;
                let room = marks.len() < TIMELINE_MARKS;
                match marks.last_mut() {
                    Some(last) if last.1 == from => last.1 = to,
                    _ if elapsed > 0 && room => marks.push((from, to)),
                    _ => {}
                }
            }
        }
        self.last_tick_ms = self.last_tick_ms.max(tick_ms);
    }
    fn observe(
        &mut self,
        tick_ms: u64,
        delay_ms: i64,
        forced_cuts: u64,
        timing_resets: u64,
        samples: &[OutputSample],
    ) {
        self.advance(tick_ms);
        if self.delay_ms != delay_ms {
            self.delay_changes += 1;
            self.delay_ms = delay_ms;
            if self.delays.len() < TIMELINE_MARKS {
                self.delays.push((self.position(), delay_ms));
            }
        }
        self.max_delay_ms = self.max_delay_ms.max(delay_ms);
        self.forced_cuts += forced_cuts.saturating_sub(self.last_forced_cuts);
        self.last_forced_cuts = forced_cuts;
        self.timing_resets += timing_resets.saturating_sub(self.last_timing_resets);
        self.last_timing_resets = timing_resets;
        for output in self.outputs.values_mut() {
            output.enabled = false;
        }
        for sample in samples {
            let output = self.outputs.entry(sample.id.clone()).or_insert_with(|| {
                self.order.push(sample.id.clone());
                OutputAccum {
                    summary: OutputSummary {
                        name: sample.name.clone(),
                        live_ms: 0,
                        off_air_ms: 0,
                        drops: 0,
                        queue_drops: 0,
                        catch_up_skips: 0,
                        never_live: false,
                        off_air: Vec::new(),
                    },
                    enabled: false,
                    live: false,
                    down: false,
                    last_dropped: 0,
                    last_catch_up_skips: 0,
                    started: false,
                    ever_enabled: false,
                    ever_live: false,
                }
            });
            let down = crate::health::output_down(&sample.state);
            if down && !output.down {
                output.summary.drops += 1;
            }
            output.summary.queue_drops += sample.dropped.saturating_sub(output.last_dropped);
            output.last_dropped = sample.dropped;
            output.summary.catch_up_skips += sample
                .catch_up_skips
                .saturating_sub(output.last_catch_up_skips);
            output.last_catch_up_skips = sample.catch_up_skips;
            output.summary.name = sample.name.clone();
            output.enabled = sample.enabled;
            output.live = sample.enabled && sample.state == "live";
            output.down = down;
            output.started |= sample.enabled && (output.live || down);
            output.ever_enabled |= sample.enabled;
            output.ever_live |= output.live;
        }
    }
    fn finish(mut self, ended_at_ms: i64, tick_ms: u64, chat: ChatSummary) -> StreamSummary {
        self.advance(tick_ms);
        let modal_delay_ms = self
            .delay_durations
            .iter()
            .max_by_key(|(delay, duration)| (*duration, *delay))
            .map(|(delay, _)| *delay)
            .unwrap_or(self.delay_ms);
        StreamSummary {
            started_at_ms: self.started_at_ms,
            ended_at_ms,
            duration_ms: self.position(),
            outputs: self
                .order
                .iter()
                .filter_map(|id| self.outputs.remove(id))
                .map(|o| OutputSummary {
                    never_live: o.ever_enabled && !o.ever_live,
                    ..o.summary
                })
                .collect(),
            delay_changes: self.delay_changes,
            forced_cuts: self.forced_cuts,
            timing_resets: self.timing_resets,
            modal_delay_ms,
            max_delay_ms: self.max_delay_ms,
            delays: self.delays,
            chat,
        }
    }
}
#[derive(Default)]
pub struct Manager {
    path: Option<PathBuf>,
    latest: Option<StreamSummary>,
    active: Option<Accumulator>,
    secret_history: Vec<String>,
    /// A stream ended and the panel has not been told that its summary is ready.
    finished: bool,
}
impl Manager {
    pub fn load(&mut self, path: PathBuf) {
        self.latest = std::fs::read(&path)
            .ok()
            .filter(|bytes| bytes.len() <= 64 * 1024)
            .and_then(|bytes| serde_json::from_slice::<StreamSummary>(&bytes).ok())
            .filter(|summary| summary.duration_ms <= i64::MAX as u64)
            .map(|mut summary| {
                for output in &mut summary.outputs {
                    output.live_ms = output.live_ms.min(summary.duration_ms);
                    output.off_air_ms = output.off_air_ms.min(summary.duration_ms - output.live_ms);
                }
                summary
            });
        self.path = Some(path);
    }
    pub fn latest(&self) -> Option<StreamSummary> {
        self.latest.clone()
    }
    pub fn active_id(&self) -> Option<u64> {
        self.active.as_ref().map(|active| active.broadcast_id)
    }
    pub fn start(
        &mut self,
        id: u64,
        clock: StreamStart,
        delay_ms: i64,
        forced_cuts: u64,
        timing_resets: u64,
    ) {
        self.active = Some(Accumulator::new(
            id,
            clock,
            delay_ms,
            forced_cuts,
            timing_resets,
        ));
        self.secret_history.clear();
    }
    pub fn observe(
        &mut self,
        tick_ms: u64,
        delay_ms: i64,
        forced_cuts: u64,
        timing_resets: u64,
        samples: &[OutputSample],
        secrets: &[String],
    ) {
        for secret in secrets {
            if !secret.is_empty() && !self.secret_history.contains(secret) {
                self.secret_history.push(secret.clone());
            }
        }
        if let Some(active) = &mut self.active {
            let safe: Vec<_> = samples
                .iter()
                .map(|sample| OutputSample {
                    name: crate::scrub(sample.name.clone(), &self.secret_history),
                    ..sample.clone()
                })
                .collect();
            active.observe(tick_ms, delay_ms, forced_cuts, timing_resets, &safe);
            active.redact_names(&self.secret_history);
        }
    }
    pub fn finish(
        &mut self,
        ended_at_ms: i64,
        tick_ms: u64,
        chat: ChatSummary,
    ) -> Result<(), String> {
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        self.secret_history.clear();
        let summary = active.finish(ended_at_ms, tick_ms, chat);
        self.latest = Some(summary.clone());
        self.finished = true;
        if let Some(path) = &self.path {
            crate::files::write_json(path, &summary)
                .map_err(|_| "Could not save the last stream.")?;
        }
        Ok(())
    }
    /// True once after each stream that ended.
    pub fn take_finished(&mut self) -> bool {
        std::mem::take(&mut self.finished)
    }
    pub fn dismiss(&mut self) -> Result<(), String> {
        if let Some(path) = &self.path {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("Could not dismiss the last stream.".into()),
            }
        }
        self.latest = None;
        Ok(())
    }
}

// unit: stream timing under an injected clock; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    fn output(id: &str, state: &str, dropped: u64) -> OutputSample {
        OutputSample {
            id: id.into(),
            name: id.into(),
            state: state.into(),
            enabled: true,
            dropped,
            catch_up_skips: 0,
        }
    }
    #[test]
    fn backwards_wall_clock_does_not_change_elapsed_stream_time() {
        let mut manager = Manager::default();
        manager.start(
            1,
            StreamStart {
                wall_ms: 20_000,
                tick_ms: 500,
                elapsed_ms: 500,
            },
            0,
            0,
            0,
        );
        manager.observe(600, 0, 0, 0, &[output("Twitch", "live", 0)], &[]);
        assert!(!manager.take_finished());
        manager
            .finish(19_000, 1500, ChatSummary::default())
            .unwrap();
        assert!(manager.take_finished(), "the panel hears of it once");
        assert!(!manager.take_finished());
        let summary = manager.latest().unwrap();
        assert_eq!(summary.duration_ms, 1500);
        assert_eq!(summary.ended_at_ms, 19_000);
        assert_eq!(summary.outputs[0].live_ms, 900);
    }

    #[test]
    fn two_outputs_track_repeated_drops_and_off_air_time_without_health_history() {
        let mut manager = Manager::default();
        manager.start(
            1,
            StreamStart {
                wall_ms: 0,
                tick_ms: 0,
                elapsed_ms: 0,
            },
            30_000,
            0,
            0,
        );
        manager.observe(
            0,
            30_000,
            0,
            0,
            &[output("Twitch", "live", 0), output("YouTube", "live", 0)],
            &[],
        );
        manager.observe(
            10_000,
            30_000,
            0,
            0,
            &[
                output("Twitch", "live", 0),
                output("YouTube", "retrying", 2),
            ],
            &[],
        );
        manager.observe(
            20_000,
            0,
            1,
            0,
            &[output("Twitch", "live", 0), output("YouTube", "live", 2)],
            &[],
        );
        manager.observe(
            30_000,
            30_000,
            1,
            0,
            &[
                output("Twitch", "live", 0),
                output("YouTube", "retrying", 3),
            ],
            &[],
        );
        manager.observe(
            35_000,
            30_000,
            1,
            0,
            &[output("Twitch", "live", 0), output("YouTube", "live", 3)],
            &[],
        );
        manager
            .finish(40_000, 40_000, ChatSummary::default())
            .unwrap();
        let summary = manager.latest().unwrap();
        let twitch = &summary.outputs[0];
        let youtube = &summary.outputs[1];
        assert!(twitch.off_air.is_empty());
        assert_eq!(youtube.off_air, [(10_000, 20_000), (30_000, 35_000)]);
        assert_eq!(summary.delays, [(0, 30_000), (20_000, 0), (30_000, 30_000)]);
        assert_eq!(
            (twitch.live_ms, twitch.off_air_ms, twitch.drops),
            (40_000, 0, 0)
        );
        assert_eq!(
            (
                youtube.live_ms,
                youtube.off_air_ms,
                youtube.drops,
                youtube.queue_drops
            ),
            (25_000, 15_000, 2, 3)
        );
        assert_eq!(
            (
                summary.delay_changes,
                summary.modal_delay_ms,
                summary.max_delay_ms,
                summary.forced_cuts
            ),
            (2, 30_000, 30_000, 1)
        );
    }
    #[test]
    fn delayed_start_wait_is_not_off_air_and_a_silent_output_is_never_live() {
        let mut manager = Manager::default();
        manager.start(
            1,
            StreamStart {
                wall_ms: 0,
                tick_ms: 0,
                elapsed_ms: 0,
            },
            30_000,
            0,
            0,
        );
        let both =
            |twitch: &str, custom: &str| [output("Twitch", twitch, 0), output("Custom", custom, 0)];
        manager.observe(0, 30_000, 0, 0, &both("idle", "idle"), &[]);
        manager.observe(28_000, 30_000, 0, 0, &both("connecting", "connecting"), &[]);
        manager.observe(30_000, 30_000, 0, 0, &both("live", "connecting"), &[]);
        manager.observe(40_000, 30_000, 0, 0, &both("retrying", "connecting"), &[]);
        manager.observe(45_000, 30_000, 0, 0, &both("live", "connecting"), &[]);
        manager
            .finish(50_000, 50_000, ChatSummary::default())
            .unwrap();
        let summary = manager.latest().unwrap();
        let (twitch, custom) = (&summary.outputs[0], &summary.outputs[1]);
        assert_eq!(
            (
                twitch.live_ms,
                twitch.off_air_ms,
                twitch.drops,
                twitch.never_live
            ),
            (15_000, 5_000, 1, false)
        );
        assert_eq!(
            (custom.off_air_ms, custom.drops, custom.never_live),
            (0, 0, true)
        );
    }
    #[test]
    fn skips_and_timing_resets_count_from_the_broadcast_start() {
        let mut manager = Manager::default();
        // Counters already at 2 resets from an earlier broadcast on the same engine.
        manager.start(
            1,
            StreamStart {
                wall_ms: 0,
                tick_ms: 0,
                elapsed_ms: 0,
            },
            0,
            0,
            2,
        );
        let skips = |n| OutputSample {
            catch_up_skips: n,
            ..output("Twitch", "live", 0)
        };
        manager.observe(0, 0, 0, 2, &[skips(0)], &[]);
        manager.observe(1_000, 0, 0, 3, &[skips(1)], &[]);
        manager.observe(2_000, 0, 0, 3, &[skips(4)], &[]);
        manager
            .finish(3_000, 3_000, ChatSummary::default())
            .unwrap();
        let summary = manager.latest().unwrap();
        assert_eq!(summary.timing_resets, 1);
        assert_eq!(summary.outputs[0].catch_up_skips, 4);
    }

    #[test]
    fn a_summary_saved_before_skips_were_recorded_still_loads() {
        let folder = std::env::temp_dir().join(format!(
            "mora-summary-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = folder.join("last-stream.json");
        let mut manager = Manager::default();
        manager.load(path.clone());
        manager.start(
            1,
            StreamStart {
                wall_ms: 0,
                tick_ms: 0,
                elapsed_ms: 0,
            },
            0,
            0,
            0,
        );
        manager.observe(0, 0, 0, 0, &[output("Twitch", "live", 0)], &[]);
        manager
            .finish(1_000, 1_000, ChatSummary::default())
            .unwrap();
        // Rewrite the saved file as the previous version wrote it: without the new fields.
        let mut saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        saved
            .as_object_mut()
            .unwrap()
            .remove("timing_resets")
            .unwrap();
        saved["outputs"][0]
            .as_object_mut()
            .unwrap()
            .remove("catch_up_skips")
            .unwrap();
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let mut manager = Manager::default();
        manager.load(path);
        let summary = manager.latest().expect("an older summary must still load");
        assert_eq!(summary.timing_resets, 0);
        assert_eq!(summary.outputs[0].catch_up_skips, 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn latest_summary_round_trips_dismisses_and_scrubs_a_key_in_an_output_name() {
        let folder = std::env::temp_dir().join(format!(
            "mora-summary-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = folder.join("last-stream.json");
        let mut manager = Manager::default();
        manager.load(path.clone());
        manager.start(
            1,
            StreamStart {
                wall_ms: 100,
                tick_ms: 100,
                elapsed_ms: 0,
            },
            0,
            0,
            0,
        );
        let mut sample = output("output", "live", 0);
        sample.name = "YouTube SENTINELstreamkey".into();
        manager.observe(100, 0, 0, 0, &[sample], &["SENTINELstreamkey".into()]);
        let mut renamed = output("output", "live", 0);
        renamed.name = "YouTube SENTINELstreamkey".into();
        manager.observe(150, 0, 0, 0, &[renamed], &["new-key".into()]);
        manager.finish(200, 200, ChatSummary::default()).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        assert!(!bytes.contains("SENTINELstreamkey"));
        assert!(bytes.contains(crate::REDACTED));
        let mut loaded = Manager::default();
        loaded.load(path.clone());
        assert_eq!(loaded.latest().unwrap().duration_ms, 100);
        loaded.dismiss().unwrap();
        assert!(loaded.latest().is_none());
        assert!(!path.exists());
        std::fs::remove_dir(folder).unwrap();
    }
}
