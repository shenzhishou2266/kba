//! Playback lifecycle state machine.
//!
//! The audio thread reports everything the UI needs through `PlayerSnapshot`.
//! This module turns a pair of snapshots (the one before a poll and the one
//! after it) into explicit effects: track ended, latency measurement finished,
//! recording finished, the take is ready to be scored, and autoplay should
//! start. It owns no player and touches no UI, so all of it can be tested with
//! plain snapshots.
//!
//! Only a few fields on the "before" side feed the edge decisions, so the flow
//! remembers just those (`FlowFacts`) instead of deep-copying a whole
//! `PlayerSnapshot` on every poll. The caller still hands it the pre-poll
//! snapshot, which keeps the previous side exactly what the session held before
//! the refresh even when the session snapshot was cleared in between.
//!
//! `PlaybackSession` still lives on `RootView` in this step; the flow only
//! consumes its snapshots and the caller executes the returned effects.

use kba_audio::{EngineError, PlayerSnapshot, PlayerStatus};

/// The only fields an edge decision reads from the previous snapshot.
///
/// `Copy` and free of the snapshot's strings and level array, so a poll never
/// deep-copies a `PlayerSnapshot`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FlowFacts {
    test_running: bool,
    saving: bool,
    playing: bool,
    duration_ms: u64,
    position_ms: u64,
}

impl FlowFacts {
    fn of(snapshot: &PlayerSnapshot) -> Self {
        Self {
            test_running: snapshot.microphone.test_running,
            saving: snapshot.take.saving,
            playing: snapshot.transport.playing,
            duration_ms: snapshot.transport.duration_ms,
            position_ms: snapshot.transport.position_ms,
        }
    }
}

/// Something the caller must do after a tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackEffect {
    /// The last track reached its end and the falling edge was detected.
    TrackEnded,
    /// A latency test just finished. Exactly one of the two fields is set.
    LatencyMeasured {
        result_ms: Option<u32>,
        error: Option<EngineError>,
    },
    /// A recording just finished saving.
    SaveFinished { error: Option<EngineError> },
    /// An armed autoplay reached a genuinely new load and may start playing.
    StartAutoplay { seek_zero: bool },
    /// Autoplay was waiting but the load failed, so it was cancelled.
    AutoplayFailed,
}

/// One pending autoplay request.
#[derive(Clone, Copy, Debug, Default)]
struct AutoplayWait {
    pending: bool,
    after_serial: u64,
    saw_loading: bool,
}

/// Playback lifecycle state that outlives a single poll.
#[derive(Clone, Debug, Default)]
pub(crate) struct PlaybackFlow {
    autoplay: AutoplayWait,
    /// Edge-relevant facts from the snapshot before the current poll.
    previous: FlowFacts,
}

impl PlaybackFlow {
    /// Arms autoplay for the next load. `after_serial` is the serial observed
    /// before the load request, so only a newer serial counts as that load.
    pub(crate) fn arm_autoplay(&mut self, after_serial: u64) {
        self.autoplay = AutoplayWait {
            pending: true,
            after_serial,
            saw_loading: false,
        };
    }

    pub(crate) fn cancel_autoplay(&mut self) {
        self.autoplay.pending = false;
        self.autoplay.saw_loading = false;
    }

    pub(crate) fn is_autoplay_pending(&self) -> bool {
        self.autoplay.pending
    }

    /// Forgets every per-song latch. Used when the selected song changes.
    #[allow(dead_code)] // Part of the state machine surface used by the tests.
    pub(crate) fn reset_for_song(&mut self) {
        self.autoplay = AutoplayWait::default();
    }

    /// Records the edge-relevant facts from the snapshot taken before the
    /// audio refresh. Call this once at the start of a poll, then pass the
    /// refreshed snapshot to [`Self::tick`]; no snapshot is cloned.
    pub(crate) fn begin_tick(&mut self, snapshot: &PlayerSnapshot) {
        self.previous = FlowFacts::of(snapshot);
    }

    /// Consumes the poll and returns the effects to execute.
    pub(crate) fn tick(&mut self, current: &PlayerSnapshot) -> Vec<PlaybackEffect> {
        let previous = self.previous;
        let mut effects = Vec::new();

        // Latency test edge: a test that was running last poll is done now.
        if previous.test_running && !current.microphone.test_running {
            let (result_ms, error) =
                match current.microphone.test_result_ms {
                    Some(milliseconds) => (Some(milliseconds), None),
                    None => {
                        (
                            None,
                            Some(current.microphone.test_error.clone().unwrap_or_else(|| {
                                EngineError::Latency("延迟测试失败".to_string())
                            })),
                        )
                    }
                };
            effects.push(PlaybackEffect::LatencyMeasured { result_ms, error });
        }

        // Save edge: recording export finished.
        if previous.saving && !current.take.saving {
            effects.push(PlaybackEffect::SaveFinished {
                error: current.take.error.clone(),
            });
        }

        // The nine original end conditions. They intentionally read the
        // previous snapshot for the playing/duration/position side of the
        // falling edge, and the current one for recording/take/test state.
        let ended = previous.playing
            && !previous.test_running
            && !current.microphone.test_running
            && !self.is_autoplay_pending()
            && !current.transport.playing
            && !current.take.recording
            && current.take.pending.is_none()
            && previous.duration_ms > 0
            && previous.position_ms + 500 >= previous.duration_ms;
        if ended {
            effects.push(PlaybackEffect::TrackEnded);
        }

        // Autoplay: only a genuinely new load (serial advanced or loading was
        // observed) starts playback; an old Ready snapshot keeps waiting.
        if self.autoplay.pending {
            match current.transport.status {
                PlayerStatus::Error => {
                    self.autoplay.pending = false;
                    self.autoplay.saw_loading = false;
                    effects.push(PlaybackEffect::AutoplayFailed);
                }
                PlayerStatus::Ready => {
                    let new_load = current.transport.load_serial > self.autoplay.after_serial;
                    if self.autoplay.saw_loading || new_load {
                        effects.push(PlaybackEffect::StartAutoplay {
                            seek_zero: current.transport.position_ms > 0,
                        });
                        self.autoplay.pending = false;
                        self.autoplay.saw_loading = false;
                    }
                }
                PlayerStatus::Idle | PlayerStatus::Loading => {
                    self.autoplay.saw_loading = true;
                }
            }
        }

        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kba_audio::TakeSummary;

    fn tick(
        flow: &mut PlaybackFlow,
        previous: &PlayerSnapshot,
        current: &PlayerSnapshot,
    ) -> Vec<PlaybackEffect> {
        flow.begin_tick(previous);
        flow.tick(current)
    }

    fn take() -> TakeSummary {
        TakeSummary {
            start_ms: 0,
            duration_ms: 1_000,
            sample_rate: 44_100,
            preview_start_ms: 0,
            preview_end_ms: 1_000,
            score: std::sync::Arc::new(kba_core::scoring::ScoreSummary::unscored()),
        }
    }

    /// A playing snapshot and the stopped snapshot one poll later.
    fn end_pair(position_ms: u64, duration_ms: u64) -> (PlayerSnapshot, PlayerSnapshot) {
        let mut previous = PlayerSnapshot::default();
        previous.transport.status = PlayerStatus::Ready;
        previous.transport.playing = true;
        previous.transport.position_ms = position_ms;
        previous.transport.duration_ms = duration_ms;
        let mut current = previous.clone();
        current.transport.playing = false;
        (previous, current)
    }

    fn contains(effects: &[PlaybackEffect], wanted: &PlaybackEffect) -> bool {
        effects.iter().any(|effect| effect == wanted)
    }

    #[test]
    fn all_nine_end_conditions_trigger_track_ended() {
        let mut flow = PlaybackFlow::default();
        let (previous, current) = end_pair(9_500, 10_000);
        let effects = tick(&mut flow, &previous, &current);
        assert!(contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_requires_the_previous_poll_to_have_been_playing() {
        let mut flow = PlaybackFlow::default();
        let (mut previous, current) = end_pair(9_500, 10_000);
        previous.transport.playing = false;
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_requires_the_current_poll_to_be_stopped() {
        let mut flow = PlaybackFlow::default();
        let (previous, mut current) = end_pair(9_500, 10_000);
        current.transport.playing = true;
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_requires_a_positive_previous_duration() {
        let mut flow = PlaybackFlow::default();
        let (previous, current) = end_pair(0, 0);
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_window_includes_the_last_500_ms_but_not_501() {
        let mut at_boundary = PlaybackFlow::default();
        let (previous, current) = end_pair(9_500, 10_000);
        assert!(contains(
            &tick(&mut at_boundary, &previous, &current),
            &PlaybackEffect::TrackEnded
        ));

        let mut just_outside = PlaybackFlow::default();
        let (previous, current) = end_pair(9_499, 10_000);
        assert!(!contains(
            &tick(&mut just_outside, &previous, &current),
            &PlaybackEffect::TrackEnded
        ));
    }

    #[test]
    fn end_fires_once_on_a_falling_edge() {
        let mut flow = PlaybackFlow::default();
        let (previous, current) = end_pair(10_000, 10_000);

        let first = tick(&mut flow, &previous, &current);
        assert!(contains(&first, &PlaybackEffect::TrackEnded));

        let second = tick(&mut flow, &current, &current);
        assert!(!contains(&second, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_is_suppressed_while_recording() {
        let mut flow = PlaybackFlow::default();
        let (previous, mut current) = end_pair(10_000, 10_000);
        current.take.recording = true;
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_is_suppressed_while_a_take_is_waiting() {
        let mut flow = PlaybackFlow::default();
        let (previous, mut current) = end_pair(10_000, 10_000);
        current.take.pending = Some(take());
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn end_is_suppressed_during_a_latency_test() {
        let mut flow = PlaybackFlow::default();
        let (previous, mut current) = end_pair(10_000, 10_000);
        current.microphone.test_running = true;
        assert!(!contains(
            &tick(&mut flow, &previous, &current),
            &PlaybackEffect::TrackEnded
        ));

        let mut flow = PlaybackFlow::default();
        let (mut previous, current) = end_pair(10_000, 10_000);
        previous.microphone.test_running = true;
        assert!(!contains(
            &tick(&mut flow, &previous, &current),
            &PlaybackEffect::TrackEnded
        ));
    }

    #[test]
    fn end_is_suppressed_while_autoplay_is_pending() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(0);
        let (previous, current) = end_pair(10_000, 10_000);
        let effects = tick(&mut flow, &previous, &current);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
        assert!(flow.is_autoplay_pending());
    }

    #[test]
    fn autoplay_failure_cancels_the_wait() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(5);

        let previous = PlayerSnapshot::default();
        let mut current = previous.clone();
        current.transport.status = PlayerStatus::Error;

        let effects = tick(&mut flow, &previous, &current);
        assert_eq!(effects, vec![PlaybackEffect::AutoplayFailed]);
        assert!(!flow.is_autoplay_pending());
    }

    #[test]
    fn autoplay_starts_once_after_a_new_serial() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(5);

        let previous = PlayerSnapshot::default();
        let mut current = previous.clone();
        current.transport.status = PlayerStatus::Ready;
        current.transport.load_serial = 6;

        let effects = tick(&mut flow, &previous, &current);
        assert_eq!(
            effects,
            vec![PlaybackEffect::StartAutoplay { seek_zero: false }]
        );
        assert!(!flow.is_autoplay_pending());

        let again = tick(&mut flow, &current, &current);
        assert!(again.is_empty());
    }

    #[test]
    fn old_ready_snapshot_keeps_autoplay_waiting() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(5);

        let previous = PlayerSnapshot::default();
        let mut current = previous.clone();
        current.transport.status = PlayerStatus::Ready;
        current.transport.load_serial = 5;

        let effects = tick(&mut flow, &previous, &current);
        assert!(effects.is_empty());
        assert!(flow.is_autoplay_pending());
    }

    #[test]
    fn observing_loading_then_ready_starts_autoplay() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(5);

        let previous = PlayerSnapshot::default();
        let mut loading = previous.clone();
        loading.transport.status = PlayerStatus::Loading;
        loading.transport.load_serial = 5;

        assert!(tick(&mut flow, &previous, &loading).is_empty());
        assert!(flow.is_autoplay_pending());

        let mut ready = loading.clone();
        ready.transport.status = PlayerStatus::Ready;
        let effects = tick(&mut flow, &loading, &ready);
        assert_eq!(
            effects,
            vec![PlaybackEffect::StartAutoplay { seek_zero: false }]
        );
        assert!(!flow.is_autoplay_pending());
    }

    #[test]
    fn autoplay_seeks_to_zero_only_when_the_new_load_is_off_zero() {
        let mut with_position = PlaybackFlow::default();
        with_position.arm_autoplay(5);
        let previous = PlayerSnapshot::default();
        let mut current = previous.clone();
        current.transport.status = PlayerStatus::Ready;
        current.transport.load_serial = 6;
        current.transport.position_ms = 1_200;
        assert_eq!(
            tick(&mut with_position, &previous, &current),
            vec![PlaybackEffect::StartAutoplay { seek_zero: true }]
        );

        let mut at_zero = PlaybackFlow::default();
        at_zero.arm_autoplay(5);
        let current = PlayerSnapshot {
            transport: kba_audio::TransportSnapshot {
                status: PlayerStatus::Ready,
                load_serial: 6,
                ..Default::default()
            },
            ..PlayerSnapshot::default()
        };
        assert_eq!(
            tick(&mut at_zero, &previous, &current),
            vec![PlaybackEffect::StartAutoplay { seek_zero: false }]
        );
    }

    #[test]
    fn cancelled_autoplay_does_not_start() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(5);
        flow.cancel_autoplay();

        let previous = PlayerSnapshot::default();
        let mut current = previous.clone();
        current.transport.status = PlayerStatus::Ready;
        current.transport.load_serial = 6;

        assert!(tick(&mut flow, &previous, &current).is_empty());
        assert!(!flow.is_autoplay_pending());
    }

    #[test]
    fn latency_measured_fires_once_on_the_finishing_edge() {
        let mut flow = PlaybackFlow::default();
        let mut previous = PlayerSnapshot::default();
        previous.microphone.test_running = true;
        let mut current = previous.clone();
        current.microphone.test_running = false;
        current.microphone.test_result_ms = Some(42);

        assert_eq!(
            tick(&mut flow, &previous, &current),
            vec![PlaybackEffect::LatencyMeasured {
                result_ms: Some(42),
                error: None,
            }]
        );
        assert!(tick(&mut flow, &current, &current).is_empty());
    }

    #[test]
    fn failed_latency_test_carries_the_error_or_a_default() {
        let mut flow = PlaybackFlow::default();
        let mut previous = PlayerSnapshot::default();
        previous.microphone.test_running = true;
        let mut current = previous.clone();
        current.microphone.test_running = false;
        current.microphone.test_error = Some(EngineError::Latency("麦克风没有响应".to_string()));

        assert_eq!(
            tick(&mut flow, &previous, &current),
            vec![PlaybackEffect::LatencyMeasured {
                result_ms: None,
                error: Some(EngineError::Latency("麦克风没有响应".to_string())),
            }]
        );

        let mut flow = PlaybackFlow::default();
        previous.microphone.test_error = None;
        current.microphone.test_error = None;
        let effects = tick(&mut flow, &previous, &current);
        assert_eq!(
            effects,
            vec![PlaybackEffect::LatencyMeasured {
                result_ms: None,
                error: Some(EngineError::Latency("延迟测试失败".to_string())),
            }]
        );
    }

    #[test]
    fn save_finished_fires_once_on_the_finishing_edge() {
        let mut flow = PlaybackFlow::default();
        let mut previous = PlayerSnapshot::default();
        previous.take.saving = true;
        let mut current = previous.clone();
        current.take.saving = false;
        current.take.error = Some(EngineError::Recording("写入失败".to_string()));

        assert_eq!(
            tick(&mut flow, &previous, &current),
            vec![PlaybackEffect::SaveFinished {
                error: Some(EngineError::Recording("写入失败".to_string())),
            }]
        );
        assert!(tick(&mut flow, &current, &current).is_empty());
    }

    #[test]
    fn successful_save_finished_has_no_error() {
        let mut flow = PlaybackFlow::default();
        let mut previous = PlayerSnapshot::default();
        previous.take.saving = true;
        let mut current = previous.clone();
        current.take.saving = false;

        assert_eq!(
            tick(&mut flow, &previous, &current),
            vec![PlaybackEffect::SaveFinished { error: None }]
        );
    }

    #[test]
    fn reset_for_song_clears_autoplay() {
        let mut flow = PlaybackFlow::default();
        flow.arm_autoplay(9);
        let previous = PlayerSnapshot::default();
        let mut with_take = previous.clone();
        with_take.take.pending = Some(take());
        let _ = tick(&mut flow, &previous, &with_take);
        assert!(flow.is_autoplay_pending());

        flow.reset_for_song();
        assert!(!flow.is_autoplay_pending());
    }

    #[test]
    fn unchanged_snapshots_produce_no_effects() {
        let mut flow = PlaybackFlow::default();
        let snapshot = PlayerSnapshot::default();
        assert!(tick(&mut flow, &snapshot, &snapshot).is_empty());
    }

    #[test]
    fn an_unchanged_poll_after_a_tick_produces_no_effects() {
        let mut flow = PlaybackFlow::default();
        let mut snapshot = PlayerSnapshot::default();
        snapshot.transport.status = PlayerStatus::Ready;
        snapshot.transport.playing = true;
        snapshot.transport.duration_ms = 10_000;
        snapshot.transport.position_ms = 4_000;

        assert!(tick(&mut flow, &snapshot, &snapshot).is_empty());
        // The previous side is re-read from the pre-poll snapshot each tick,
        // so an unchanged snapshot stays quiet on the following poll too.
        assert!(tick(&mut flow, &snapshot, &snapshot).is_empty());
    }

    #[test]
    fn the_previous_side_is_the_pre_poll_snapshot_not_the_last_tick() {
        // One poll observes a playing snapshot near its end. If the session
        // snapshot is cleared before the next poll, the previous side must be
        // the cleared snapshot, not the last poll's current one, or a stale
        // TrackEnded would leak across the clear.
        let mut flow = PlaybackFlow::default();
        let mut playing = PlayerSnapshot::default();
        playing.transport.playing = true;
        playing.transport.duration_ms = 10_000;
        playing.transport.position_ms = 10_000;
        assert!(tick(&mut flow, &PlayerSnapshot::default(), &playing).is_empty());

        let cleared = PlayerSnapshot::default();
        let effects = tick(&mut flow, &cleared, &cleared);
        assert!(!contains(&effects, &PlaybackEffect::TrackEnded));
    }

    #[test]
    fn a_cleared_snapshot_does_not_fake_a_save_finish_edge() {
        let mut flow = PlaybackFlow::default();
        let mut saving = PlayerSnapshot::default();
        saving.take.saving = true;
        assert!(tick(&mut flow, &PlayerSnapshot::default(), &saving).is_empty());

        let cleared = PlayerSnapshot::default();
        let effects = tick(&mut flow, &cleared, &cleared);
        assert!(!contains(
            &effects,
            &PlaybackEffect::SaveFinished { error: None }
        ));
    }

    #[test]
    fn a_cleared_snapshot_does_not_fake_a_latency_edge() {
        let mut flow = PlaybackFlow::default();
        let mut testing = PlayerSnapshot::default();
        testing.microphone.test_running = true;
        assert!(tick(&mut flow, &PlayerSnapshot::default(), &testing).is_empty());

        let cleared = PlayerSnapshot::default();
        let effects = tick(&mut flow, &cleared, &cleared);
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, PlaybackEffect::LatencyMeasured { .. }))
        );
    }
}
