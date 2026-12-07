//! State owned by the singing stage: loaded stems, lyrics scrolling, the pitch
//! graphs and the mixer drag. Rendering and audio/IO effects stay on
//! `RootView`; this module only keeps the data and the pure decisions.

use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use gpui::{ScrollHandle, point, px};
use kba_audio::{PlayerSnapshot, ReferencePitchPoint};
use kba_core::pitch::snap_to_reference_octave;
use kba_core::scoring::{LineRange, PitchPoint as ScorePitchPoint, ScorePlan, build_plan};
use kba_core::{AudioPathsView, LyricSegment};

use super::MixerTarget;
use super::screens::kit::active_lyric_index;

/// Replay a little before the line when resuming, so the singer has a run-up
/// instead of the line starting the instant playback continues.
const RESUME_LEAD_MS: u64 = 2_000;
/// Measurements this close to an existing point replace it instead of piling
/// up duplicates when review playback revisits the same position.
const PITCH_POINT_MERGE_MS: u64 = 25;
const PITCH_POINT_LIMIT: usize = 20_000;
const PITCH_POINT_DRAIN: usize = 5_000;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PitchPoint {
    pub(crate) position_ms: u64,
    pub(crate) reference_hz: Option<f32>,
    pub(crate) mic_hz: Option<f32>,
}

pub(crate) struct SingStage {
    audio: Option<AudioPathsView>,
    audio_error: Option<String>,

    lyrics: Vec<LyricSegment>,
    lyrics_for: Option<String>,
    lyrics_scroll: ScrollHandle,
    show_readings: bool,
    lyrics_hold_until: Option<Instant>,

    mixer_drag: Option<MixerTarget>,

    pitch_points: Vec<PitchPoint>,
    reference_pitch: Vec<ReferencePitchPoint>,
    reference_pitch_loaded: bool,
    reference_pitch_generation: u64,
    /// Last plan sent to the audio engine for this lyrics/reference pair.
    score_plan_key: Option<(u64, Option<String>)>,
    last_pitch_serial: u64,
    /// While set, new pitch points are ignored until the run-up reaches this
    /// song position, so a resumed take keeps its earlier graph.
    pitch_capture_gate_ms: Option<u64>,
}

impl Default for SingStage {
    fn default() -> Self {
        Self::new()
    }
}

impl SingStage {
    pub(crate) fn new() -> Self {
        Self {
            audio: None,
            audio_error: None,
            lyrics: Vec::new(),
            lyrics_for: None,
            lyrics_scroll: ScrollHandle::new(),
            show_readings: true,
            lyrics_hold_until: None,
            mixer_drag: None,
            pitch_points: Vec::new(),
            reference_pitch: Vec::new(),
            reference_pitch_loaded: false,
            reference_pitch_generation: 0,
            score_plan_key: None,
            last_pitch_serial: 0,
            pitch_capture_gate_ms: None,
        }
    }

    // ─── Loaded stems ────────────────────────────────────────────────

    pub(crate) fn set_audio(&mut self, paths: AudioPathsView) {
        self.audio = Some(paths);
        self.audio_error = None;
    }

    pub(crate) fn clear_audio(&mut self) {
        self.audio = None;
        self.audio_error = None;
    }

    /// The request for this song's paths failed; drop any stale paths and keep
    /// the message so the stage does not ask for them again.
    pub(crate) fn set_audio_error(&mut self, error: String) {
        self.audio = None;
        self.audio_error = Some(error);
    }

    pub(crate) fn clear_audio_error(&mut self) {
        self.audio_error = None;
    }

    pub(crate) fn audio(&self) -> Option<&AudioPathsView> {
        self.audio.as_ref()
    }

    pub(crate) fn audio_error(&self) -> Option<&str> {
        self.audio_error.as_deref()
    }

    // ─── Lyrics ─────────────────────────────────────────────────────

    /// Stores lyrics together with the song they belong to. An empty vector is
    /// still owned by `song_id`, matching a failed lyrics request.
    pub(crate) fn set_lyrics(&mut self, song_id: String, lyrics: Vec<LyricSegment>) {
        self.lyrics = lyrics;
        self.lyrics_for = Some(song_id);
        self.score_plan_key = None;
    }

    pub(crate) fn clear_lyrics(&mut self) {
        self.lyrics.clear();
        self.lyrics_for = None;
        self.score_plan_key = None;
    }

    pub(crate) fn lyrics(&self) -> &[LyricSegment] {
        &self.lyrics
    }

    pub(crate) fn lyrics_for(&self) -> Option<&str> {
        self.lyrics_for.as_deref()
    }

    /// Whether the loaded lyrics belong to `song_id`. Late worker results for a
    /// previously selected song are dropped with this check.
    pub(crate) fn owns_lyrics(&self, song_id: &str) -> bool {
        self.lyrics_for.as_deref() == Some(song_id)
    }

    pub(crate) fn lyrics_scroll(&self) -> &ScrollHandle {
        &self.lyrics_scroll
    }

    pub(crate) fn reset_lyrics_scroll(&self) {
        self.lyrics_scroll.set_offset(point(px(0.0), px(0.0)));
    }

    pub(crate) fn lyrics_hold_until(&self) -> Option<Instant> {
        self.lyrics_hold_until
    }

    pub(crate) fn set_lyrics_hold_until(&mut self, until: Option<Instant>) {
        self.lyrics_hold_until = until;
    }

    pub(crate) fn take_lyrics_hold(&mut self) -> Option<Instant> {
        self.lyrics_hold_until.take()
    }

    pub(crate) fn is_lyrics_held(&self, now: Instant) -> bool {
        self.lyrics_hold_until()
            .is_some_and(|deadline| now < deadline)
    }

    // ─── Readings ───────────────────────────────────────────────────

    pub(crate) fn show_readings(&self) -> bool {
        self.show_readings
    }

    pub(crate) fn toggle_readings(&mut self) {
        self.show_readings = !self.show_readings;
    }

    /// A lyric line renders readings only when the toggle is on and the line
    /// actually carries at least one reading.
    pub(crate) fn reading_visible(&self, segment: &LyricSegment) -> bool {
        self.show_readings && segment.words.iter().any(|word| word.reading.is_some())
    }

    // ─── Mixer drag ─────────────────────────────────────────────────

    pub(crate) fn mixer_drag(&self) -> Option<MixerTarget> {
        self.mixer_drag
    }

    pub(crate) fn set_mixer_drag(&mut self, target: Option<MixerTarget>) {
        self.mixer_drag = target;
    }

    // ─── Pitch graph ────────────────────────────────────────────────

    pub(crate) fn points(&self) -> &[PitchPoint] {
        &self.pitch_points
    }

    /// Adds one measurement, replacing a nearby point so review seeks do not
    /// pile up duplicates, and keeps the graph bounded.
    ///
    /// Points stay sorted by `position_ms`: a review seek backwards inserts at
    /// the right slot instead of appending an older position after newer ones,
    /// which would break the binary-search window and the pitch graph.
    pub(crate) fn push_point(&mut self, point: PitchPoint) {
        let index = self
            .pitch_points
            .partition_point(|existing| existing.position_ms < point.position_ms);
        let previous_diff = index
            .checked_sub(1)
            .and_then(|i| self.pitch_points.get(i))
            .map(|existing| existing.position_ms.abs_diff(point.position_ms));
        let next_diff = self
            .pitch_points
            .get(index)
            .map(|existing| existing.position_ms.abs_diff(point.position_ms));

        let replace = match (previous_diff, next_diff) {
            (Some(previous), Some(next))
                if previous <= PITCH_POINT_MERGE_MS && previous <= next =>
            {
                Some(index - 1)
            }
            (_, Some(next)) if next <= PITCH_POINT_MERGE_MS => Some(index),
            (Some(previous), _) if previous <= PITCH_POINT_MERGE_MS => Some(index - 1),
            _ => None,
        };
        match replace {
            Some(index) => self.pitch_points[index] = point,
            None => self.pitch_points.insert(index, point),
        }
        if self.pitch_points.len() > PITCH_POINT_LIMIT {
            self.pitch_points.drain(..PITCH_POINT_DRAIN);
        }
    }

    /// Drops the graph only from the part that is about to be re-sung.
    pub(crate) fn trim_from(&mut self, position_ms: u64) {
        self.pitch_points
            .retain(|point| point.position_ms < position_ms);
        self.last_pitch_serial = 0;
    }

    pub(crate) fn clear_graph(&mut self) {
        self.pitch_points.clear();
        self.last_pitch_serial = 0;
        self.pitch_capture_gate_ms = None;
    }

    #[allow(dead_code)] // Part of the pitch state surface used by the tests.
    pub(crate) fn pitch_capture_gate_ms(&self) -> Option<u64> {
        self.pitch_capture_gate_ms
    }

    pub(crate) fn set_pitch_capture_gate_ms(&mut self, gate: Option<u64>) {
        self.pitch_capture_gate_ms = gate;
    }

    #[allow(dead_code)] // Part of the pitch state surface used by the tests.
    pub(crate) fn last_pitch_serial(&self) -> u64 {
        self.last_pitch_serial
    }

    /// Keeps the pitch graph data in the UI layer so the audio snapshot stays
    /// small. One point is added per pitch measurement, at the song position
    /// the measurement belongs to; reusing the previous value on every UI
    /// frame made the graph look delayed.
    pub(crate) fn capture_pitch_point(
        &mut self,
        snapshot: &PlayerSnapshot,
        song_id: Option<&str>,
    ) -> bool {
        if song_id.is_none() || !snapshot.transport.playing {
            return false;
        }
        if snapshot.take.pending.is_some() {
            self.pitch_capture_gate_ms = None;
        } else if let Some(gate) = self.pitch_capture_gate_ms {
            if snapshot.pitch.mic_position_ms < gate {
                return false;
            }
            self.pitch_capture_gate_ms = None;
            self.last_pitch_serial = 0;
        }
        let serial = snapshot.pitch.mic_serial;
        if serial == self.last_pitch_serial {
            return false;
        }
        self.last_pitch_serial = serial;

        let reference_hz = snapshot.pitch.reference_hz;
        let mic_hz = snapshot.pitch.mic_hz;
        if reference_hz.is_none() && mic_hz.is_none() {
            return false;
        }

        let point = PitchPoint {
            position_ms: snapshot.pitch.mic_position_ms,
            reference_hz,
            mic_hz: match (reference_hz, mic_hz) {
                (Some(reference), Some(mic)) => Some(snap_to_reference_octave(reference, mic)),
                (_, mic) => mic,
            },
        };
        self.push_point(point);
        true
    }

    // ─── Reference pitch track ──────────────────────────────────────

    pub(crate) fn track(&self) -> &[ReferencePitchPoint] {
        &self.reference_pitch
    }

    pub(crate) fn is_loaded(&self) -> bool {
        self.reference_pitch_loaded
    }

    pub(crate) fn generation(&self) -> u64 {
        self.reference_pitch_generation
    }

    pub(crate) fn set_reference(&mut self, track: Arc<Vec<ReferencePitchPoint>>) {
        self.reference_pitch = (*track).clone();
        self.reference_pitch_loaded = true;
        self.score_plan_key = None;
    }

    /// Clears the loaded track, its ready flag and the seen generation so the
    /// next song's track (including generation 0) is loaded again.
    pub(crate) fn clear_reference(&mut self) {
        self.reference_pitch.clear();
        self.reference_pitch_loaded = false;
        self.reference_pitch_generation = 0;
        self.score_plan_key = None;
    }

    /// Records the snapshot's generation. A changed generation means the audio
    /// thread started another song, so the old track must not be shown.
    pub(crate) fn sync_from_generation(&mut self, generation: u64) -> bool {
        if generation == self.reference_pitch_generation {
            return false;
        }
        self.reference_pitch.clear();
        self.reference_pitch_loaded = false;
        self.reference_pitch_generation = generation;
        self.score_plan_key = None;
        true
    }

    /// Keeps the UI track in step with the audio thread. The track is only
    /// copied once the analyzer reports it ready, and a generation change drops
    /// the previous song's data first.
    pub(crate) fn sync_reference_pitch(
        &mut self,
        generation: u64,
        ready: bool,
        track: Option<Arc<Vec<ReferencePitchPoint>>>,
    ) -> bool {
        let mut changed = self.sync_from_generation(generation);
        if ready
            && !self.reference_pitch_loaded
            && let Some(track) = track
        {
            self.set_reference(track);
            changed = true;
        }
        changed
    }

    /// Builds a plan once per lyrics/reference pair. The caller sends it to
    /// the audio engine; later polls return `None` until either input changes.
    pub(crate) fn take_score_plan(&mut self) -> Option<ScorePlan> {
        let lyrics_for = self.lyrics_for.clone()?;
        if !self.reference_pitch_loaded || self.lyrics.is_empty() {
            return None;
        }
        let key = (self.reference_pitch_generation, Some(lyrics_for));
        if self.score_plan_key.as_ref() == Some(&key) {
            return None;
        }

        let ranges: Vec<LineRange> = self
            .lyrics
            .iter()
            .enumerate()
            .filter(|(_, line)| !line.text.trim().is_empty() && line.end_ms > line.start_ms)
            .map(|(index, line)| LineRange {
                index,
                start_ms: line.start_ms as u64,
                end_ms: line.end_ms as u64,
            })
            .collect();
        if ranges.is_empty() {
            return None;
        }
        let reference: Vec<ScorePitchPoint> = self
            .reference_pitch
            .iter()
            .map(|point| ScorePitchPoint {
                position_ms: point.position_ms,
                hz: point.hz,
            })
            .collect();
        let plan = build_plan(&ranges, &reference);
        self.score_plan_key = Some(key);
        Some(plan)
    }

    // ─── Resume position ────────────────────────────────────────────

    /// Song positions for resuming a paused performance: a run-up position
    /// before the current line, and the line start where recording continues.
    /// In a gap the previous line is used, matching how the performance feels.
    pub(crate) fn resume_line_targets(&self, position_ms: u64) -> Option<(u64, u64)> {
        let index = active_lyric_index(&self.lyrics, position_ms.min(u32::MAX as u64) as u32)?;
        let line_start = self.lyrics[index].start_ms as u64;
        let pre_roll = line_start.saturating_sub(RESUME_LEAD_MS).min(position_ms);
        Some((pre_roll, line_start))
    }
}

/// How many lyric rows stay rendered above and below the active one. The rest
/// of the list becomes fixed-height spacers, so the rendered total height and
/// the centering maths in `root.rs` are unchanged.
pub(crate) const LYRIC_WINDOW_RADIUS: usize = 12;

/// The contiguous range of lyric rows to build for the current frame.
///
/// With an active line the window covers it plus `LYRIC_WINDOW_RADIUS` rows on
/// each side, clamped to `total`. Without one (intro or a stale index) the
/// window sits at the start of the list. `sing.rs` turns the skipped rows into
/// spacers of `LYRIC_LINE_HEIGHT` each.
pub(crate) fn lyric_window(active: Option<usize>, total: usize) -> Range<usize> {
    if total == 0 {
        return 0..0;
    }
    let span = LYRIC_WINDOW_RADIUS * 2 + 1;
    let start = match active {
        Some(index) if index < total => index.saturating_sub(LYRIC_WINDOW_RADIUS),
        _ => 0,
    };
    start..start.saturating_add(span).min(total)
}

/// Index range of the points whose position lies in `[start_ms, end_ms]`.
///
/// Pitch points are appended in song order (and `trim_from` only drops later
/// ones), so a binary search replaces the full scan that used to run for every
/// graph repaint. A debug build asserts the ordering instead of silently
/// returning a wrong range; release builds keep the fast path.
pub(crate) fn window_range<T>(
    points: &[T],
    start_ms: i64,
    end_ms: i64,
    position_ms: impl Fn(&T) -> u64,
) -> Range<usize> {
    debug_assert!(
        points
            .windows(2)
            .all(|pair| position_ms(&pair[0]) <= position_ms(&pair[1])),
        "pitch graph points must be ordered by position"
    );
    if start_ms > end_ms {
        return 0..0;
    }
    let start = points.partition_point(|point| (position_ms(point) as i64) < start_ms);
    let end = points.partition_point(|point| (position_ms(point) as i64) <= end_ms);
    if start <= end { start..end } else { 0..0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lyric(start_ms: u32, end_ms: u32) -> LyricSegment {
        LyricSegment {
            text: format!("{start_ms}"),
            start_ms,
            end_ms,
            words: Vec::new(),
        }
    }

    fn lyrics() -> Vec<LyricSegment> {
        vec![
            lyric(5_000, 9_000),
            lyric(10_000, 14_000),
            lyric(15_000, 19_000),
        ]
    }

    fn point(position_ms: u64) -> PitchPoint {
        PitchPoint {
            position_ms,
            reference_hz: Some(220.0),
            mic_hz: Some(220.0),
        }
    }

    #[test]
    fn score_plan_is_built_once_and_resets_with_inputs() {
        let mut stage = SingStage::new();
        stage.set_lyrics("song".to_string(), lyrics());
        let track: Vec<ReferencePitchPoint> = (0..200)
            .map(|index| ReferencePitchPoint {
                position_ms: index * 100,
                hz: Some(220.0),
            })
            .collect();
        assert!(stage.sync_reference_pitch(1, true, Some(Arc::new(track))));

        let plan = stage.take_score_plan().expect("plan");
        assert_eq!(plan.max_points, 300);
        assert!(stage.take_score_plan().is_none());

        stage.set_lyrics("song".to_string(), lyrics());
        assert!(stage.take_score_plan().is_some());
    }

    #[test]
    fn trim_from_drops_later_points_and_keeps_earlier_ones() {
        let mut stage = SingStage::new();
        stage.push_point(point(1_000));
        stage.push_point(point(2_000));
        stage.push_point(point(3_000));

        stage.trim_from(2_000);

        assert_eq!(
            stage
                .points()
                .iter()
                .map(|p| p.position_ms)
                .collect::<Vec<_>>(),
            vec![1_000]
        );
        assert_eq!(stage.last_pitch_serial(), 0);
    }

    #[test]
    fn push_point_inserts_a_backward_seek_at_its_sorted_position() {
        let mut stage = SingStage::new();
        stage.push_point(point(1_000));
        stage.push_point(point(3_000));
        stage.push_point(point(5_000));

        // Review playback never trims on seek, so this re-adds an earlier
        // position after newer ones; it must land in the middle, not at the end.
        stage.push_point(point(2_000));

        let positions: Vec<u64> = stage
            .points()
            .iter()
            .map(|point| point.position_ms)
            .collect();
        assert_eq!(positions, vec![1_000, 2_000, 3_000, 5_000]);
        assert!(
            stage
                .points()
                .windows(2)
                .all(|pair| pair[0].position_ms <= pair[1].position_ms)
        );
    }

    #[test]
    fn push_point_replaces_a_nearby_point_in_place() {
        let mut stage = SingStage::new();
        stage.push_point(point(1_000));
        stage.push_point(point(1_010)); // within PITCH_POINT_MERGE_MS

        assert_eq!(stage.points().len(), 1);
        assert_eq!(stage.points()[0].position_ms, 1_010);
    }

    #[test]
    fn backward_seek_points_feed_the_graph_window() {
        let mut stage = SingStage::new();
        for ms in [1_000, 2_000, 3_000] {
            stage.push_point(point(ms));
        }
        stage.push_point(point(1_500));

        let range = window_range(stage.points(), 1_200, 2_500, |point| point.position_ms);
        let window: Vec<u64> = stage.points()[range]
            .iter()
            .map(|point| point.position_ms)
            .collect();
        assert_eq!(window, vec![1_500, 2_000]);
    }

    #[test]
    fn capture_appends_only_once_per_serial() {
        let mut stage = SingStage::new();
        let mut snapshot = PlayerSnapshot {
            transport: kba_audio::TransportSnapshot {
                playing: true,
                ..Default::default()
            },
            pitch: kba_audio::PitchSnapshot {
                mic_position_ms: 1_000,
                mic_serial: 7,
                mic_hz: Some(220.0),
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(stage.capture_pitch_point(&snapshot, Some("song")));
        assert!(!stage.capture_pitch_point(&snapshot, Some("song")));
        assert_eq!(stage.points().len(), 1);
        assert_eq!(stage.last_pitch_serial(), 7);

        snapshot.pitch.mic_serial = 8;
        snapshot.pitch.mic_position_ms = 1_100;
        assert!(stage.capture_pitch_point(&snapshot, Some("song")));
        assert_eq!(stage.points().len(), 2);
    }

    #[test]
    fn capture_without_song_or_playback_does_nothing() {
        let mut stage = SingStage::new();
        let mut snapshot = PlayerSnapshot {
            transport: kba_audio::TransportSnapshot {
                playing: true,
                ..Default::default()
            },
            pitch: kba_audio::PitchSnapshot {
                mic_serial: 1,
                mic_hz: Some(220.0),
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(!stage.capture_pitch_point(&snapshot, None));
        assert!(stage.points().is_empty());

        snapshot.transport.playing = false;
        assert!(!stage.capture_pitch_point(&snapshot, Some("song")));
        assert!(stage.points().is_empty());
    }

    #[test]
    fn capture_gate_blocks_until_run_up_reaches_the_line() {
        let mut stage = SingStage::new();
        stage.set_pitch_capture_gate_ms(Some(10_000));
        let mut snapshot = PlayerSnapshot {
            transport: kba_audio::TransportSnapshot {
                playing: true,
                ..Default::default()
            },
            pitch: kba_audio::PitchSnapshot {
                mic_position_ms: 9_999,
                mic_serial: 1,
                mic_hz: Some(220.0),
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(!stage.capture_pitch_point(&snapshot, Some("song")));
        assert!(stage.points().is_empty());
        assert_eq!(stage.pitch_capture_gate_ms(), Some(10_000));

        snapshot.pitch.mic_position_ms = 10_000;
        snapshot.pitch.mic_serial = 2;
        assert!(stage.capture_pitch_point(&snapshot, Some("song")));
        assert_eq!(stage.points().len(), 1);
        assert_eq!(stage.pitch_capture_gate_ms(), None);
    }

    #[test]
    fn pending_take_clears_the_gate() {
        let mut stage = SingStage::new();
        stage.set_pitch_capture_gate_ms(Some(10_000));
        let snapshot = PlayerSnapshot {
            transport: kba_audio::TransportSnapshot {
                playing: true,
                ..Default::default()
            },
            take: kba_audio::TakeSnapshot {
                pending: Some(kba_audio::TakeSummary {
                    start_ms: 0,
                    duration_ms: 1_000,
                    sample_rate: 44_100,
                    preview_start_ms: 0,
                    preview_end_ms: 1_000,
                    score: std::sync::Arc::new(kba_core::scoring::ScoreSummary::unscored()),
                }),
                ..Default::default()
            },
            pitch: kba_audio::PitchSnapshot {
                mic_position_ms: 1_000,
                mic_serial: 1,
                mic_hz: Some(220.0),
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(stage.capture_pitch_point(&snapshot, Some("song")));
        assert_eq!(stage.pitch_capture_gate_ms(), None);
    }

    #[test]
    fn reference_generation_change_clears_then_reloads() {
        let mut stage = SingStage::new();
        let first = Arc::new(vec![ReferencePitchPoint {
            position_ms: 100,
            hz: Some(220.0),
        }]);

        assert!(stage.sync_reference_pitch(1, true, Some(first)));
        assert!(stage.is_loaded());
        assert_eq!(stage.track().len(), 1);

        let second = Arc::new(vec![
            ReferencePitchPoint {
                position_ms: 200,
                hz: Some(440.0),
            },
            ReferencePitchPoint {
                position_ms: 300,
                hz: None,
            },
        ]);
        assert!(stage.sync_reference_pitch(2, true, Some(second)));
        assert_eq!(stage.generation(), 2);
        assert_eq!(stage.track().len(), 2);
        assert_eq!(stage.track()[0].position_ms, 200);
    }

    #[test]
    fn reference_is_not_loaded_before_ready() {
        let mut stage = SingStage::new();
        let track = Arc::new(vec![ReferencePitchPoint {
            position_ms: 100,
            hz: Some(220.0),
        }]);

        // The generation is new, so the call reports a change, but the track is
        // not copied until the analyzer says it is ready.
        assert!(stage.sync_reference_pitch(1, false, Some(track)));
        assert!(!stage.is_loaded());
        assert!(stage.track().is_empty());
        assert_eq!(stage.generation(), 1);
    }

    #[test]
    fn clear_reference_forgets_track_and_generation() {
        let mut stage = SingStage::new();
        stage.sync_reference_pitch(
            4,
            true,
            Some(Arc::new(vec![ReferencePitchPoint {
                position_ms: 100,
                hz: Some(220.0),
            }])),
        );

        stage.clear_reference();

        assert!(!stage.is_loaded());
        assert!(stage.track().is_empty());
        assert_eq!(stage.generation(), 0);
    }

    #[test]
    fn clear_graph_resets_points_serial_and_gate() {
        let mut stage = SingStage::new();
        stage.push_point(point(1_000));
        stage.set_pitch_capture_gate_ms(Some(5_000));
        stage.set_mixer_drag(Some(MixerTarget::Gain(
            super::super::GainChannel::Instrumental,
        )));

        stage.clear_graph();

        assert!(stage.points().is_empty());
        assert_eq!(stage.last_pitch_serial(), 0);
        assert_eq!(stage.pitch_capture_gate_ms(), None);
        // The mixer drag belongs to the stage but is not part of the graph.
        assert!(stage.mixer_drag().is_some());
    }

    #[test]
    fn resume_targets_intro_line_and_gap() {
        let mut stage = SingStage::new();
        stage.set_lyrics("song".to_string(), lyrics());

        // Before the first line there is nothing to resume.
        assert_eq!(stage.resume_line_targets(1_000), None);

        // Inside the second line the run-up starts two seconds earlier.
        assert_eq!(stage.resume_line_targets(12_000), Some((8_000, 10_000)));

        // In a gap the previous line is the resume target.
        assert_eq!(stage.resume_line_targets(9_600), Some((3_000, 5_000)));

        // The first line, before the 2s lead exists, starts at zero.
        assert_eq!(stage.resume_line_targets(5_500), Some((3_000, 5_000)));
    }

    #[test]
    fn resume_targets_use_next_line_at_its_start() {
        let mut stage = SingStage::new();
        stage.set_lyrics("song".to_string(), lyrics());

        assert_eq!(stage.resume_line_targets(15_000), Some((13_000, 15_000)));
    }

    #[test]
    fn toggle_readings_flips_and_only_affects_lines_with_readings() {
        let mut stage = SingStage::new();
        assert!(stage.show_readings());

        let mut with_reading = lyric(0, 1_000);
        with_reading.words.push(kba_core::LyricWord {
            text: "歌".to_string(),
            start_ms: 0,
            end_ms: 500,
            reading: Some("ge".to_string()),
        });
        let without = lyric(1_000, 2_000);

        assert!(stage.reading_visible(&with_reading));
        assert!(!stage.reading_visible(&without));

        stage.toggle_readings();
        assert!(!stage.show_readings());
        assert!(!stage.reading_visible(&with_reading));

        stage.toggle_readings();
        assert!(stage.show_readings());
        assert!(stage.reading_visible(&with_reading));
    }

    #[test]
    fn lyrics_ownership_follows_the_selected_song() {
        let mut stage = SingStage::new();
        stage.set_lyrics("song-a".to_string(), lyrics());
        assert!(stage.owns_lyrics("song-a"));
        assert!(!stage.owns_lyrics("song-b"));

        stage.set_lyrics("song-b".to_string(), vec![lyric(0, 1_000)]);
        assert!(!stage.owns_lyrics("song-a"));
        assert!(stage.owns_lyrics("song-b"));
        assert_eq!(stage.lyrics().len(), 1);

        stage.clear_lyrics();
        assert_eq!(stage.lyrics_for(), None);
        assert!(stage.lyrics().is_empty());
    }

    #[test]
    fn failed_lyrics_still_remember_their_song() {
        let mut stage = SingStage::new();
        stage.set_lyrics("song".to_string(), Vec::new());

        assert!(stage.owns_lyrics("song"));
        assert!(stage.lyrics().is_empty());
    }

    #[test]
    fn empty_stage_accessors_do_not_panic() {
        let mut stage = SingStage::new();
        assert!(stage.audio().is_none());
        assert_eq!(stage.audio_error(), None);
        assert!(stage.lyrics().is_empty());
        assert_eq!(stage.lyrics_for(), None);
        assert!(stage.points().is_empty());
        assert!(stage.track().is_empty());
        assert!(!stage.is_loaded());
        assert_eq!(stage.resume_line_targets(0), None);

        assert!(!stage.sync_from_generation(0));
        assert!(stage.sync_from_generation(1));
        stage.trim_from(0);
        stage.reset_lyrics_scroll();
        assert_eq!(stage.take_lyrics_hold(), None);
        assert!(!stage.is_lyrics_held(Instant::now()));
        stage.clear_audio();
        stage.clear_audio_error();
        stage.clear_reference();
        stage.clear_graph();
        stage.clear_lyrics();
    }

    #[test]
    fn window_range_includes_only_points_inside_the_window() {
        let positions = [0u64, 1_000, 2_000, 3_000, 4_000];

        let range = window_range(&positions, 1_000, 3_000, |position| *position);
        assert_eq!(&positions[range], &[1_000, 2_000, 3_000]);

        // Both ends are inclusive, matching the old filter.
        let range = window_range(&positions, 2_001, 3_999, |position| *position);
        assert_eq!(&positions[range], &[3_000]);

        let range = window_range(&positions, -5_000, 0, |position| *position);
        assert_eq!(&positions[range], &[0]);
    }

    #[test]
    fn window_range_is_empty_outside_the_points() {
        let positions = [0u64, 1_000, 2_000];

        assert!(window_range(&positions, 3_000, 4_000, |position| *position).is_empty());
        assert!(window_range(&positions, 2_000, 1_000, |position| *position).is_empty());

        let empty: [u64; 0] = [];
        assert!(window_range(&empty, 0, 1_000, |position| *position).is_empty());
    }

    #[test]
    fn window_range_keeps_position_order() {
        let mut stage = SingStage::new();
        for position_ms in [1_000, 2_000, 3_000] {
            stage.push_point(point(position_ms));
        }

        let range = window_range(stage.points(), 1_000, 3_000, |point| point.position_ms);
        let positions = stage.points()[range]
            .iter()
            .map(|point| point.position_ms)
            .collect::<Vec<_>>();
        assert_eq!(positions, vec![1_000, 2_000, 3_000]);
        assert!(positions.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "ordered")]
    fn window_range_asserts_unsorted_points() {
        let positions = [2_000u64, 1_000];
        let _ = window_range(&positions, 0, 3_000, |position| *position);
    }

    #[test]
    fn lyric_window_without_active_starts_at_the_top() {
        assert_eq!(lyric_window(None, 100), 0..LYRIC_WINDOW_RADIUS * 2 + 1);

        // A short list renders whole.
        assert_eq!(lyric_window(None, 3), 0..3);
    }

    #[test]
    fn lyric_window_covers_the_active_line_at_both_edges() {
        let total = 100;
        let span = LYRIC_WINDOW_RADIUS * 2 + 1;

        assert_eq!(lyric_window(Some(0), total), 0..span);

        let middle = 50;
        assert_eq!(
            lyric_window(Some(middle), total),
            middle - LYRIC_WINDOW_RADIUS..middle + LYRIC_WINDOW_RADIUS + 1
        );

        let last = total - 1;
        assert_eq!(
            lyric_window(Some(last), total),
            last.saturating_sub(LYRIC_WINDOW_RADIUS)..total
        );
    }

    #[test]
    fn lyric_window_is_empty_without_lines() {
        assert_eq!(lyric_window(None, 0), 0..0);
        assert_eq!(lyric_window(Some(0), 0), 0..0);
    }

    #[test]
    fn lyric_window_stays_inside_the_list() {
        for total in 0..=80 {
            for active in 0..total {
                let window = lyric_window(Some(active), total);
                assert!(window.start <= window.end);
                assert!(window.end <= total);
                assert!(window.contains(&active));
            }
        }

        // An index past the end cannot happen for loaded lyrics, but must not
        // panic or spill past the list.
        assert_eq!(lyric_window(Some(999), 10), 0..10);
    }
}
