//! Pure scoring model shared by the audio engine and the UI.
//!
//! The score is additive: every valid lyric line is worth 100 points. A line
//! earns `coverage × (pitch × 70% + rhythm × 30%)`; missing a line leaves its
//! 100 points unclaimed. The song maximum therefore depends on the number of
//! valid lines, not on a fixed 1000-point scale.
//!
//! This module has no audio-device, GPUI or `app-core` dependencies. The audio
//! side only feeds [`PitchSample`] values and per-line rhythm qualities; the UI
//! only reads [`ScoreSummary`].

use crate::pitch::frequency_to_semitone;

/// Points available for one valid lyric line.
pub const LINE_POINTS: u16 = 100;

/// Current formula version written into the sidecar.
pub const SCORING_VERSION: u32 = 2;

/// A line needs at least this much pitched reference before it can be scored.
pub const MIN_LINE_VOICED_MS: u64 = 150;

/// Score windows are aligned to the 10 Hz reference-pitch track.
pub const WINDOW_MS: u64 = 100;

/// Below this error a window gets full pitch credit.
pub const FULL_CREDIT_CENTS: f32 = 60.0;

/// At or above this error a window gets no pitch credit.
pub const ZERO_CENTS: f32 = 300.0;

/// RMS gate used to decide whether the microphone produced a voiced window.
/// Pitch detection has its own gate; this one only affects coverage.
pub const MIC_RMS_GATE: f32 = 0.005;

/// The grade shown instead of stars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Grade {
    Sss,
    Ss,
    S,
    A,
    B,
    #[default]
    C,
    D,
}

impl Grade {
    pub const ALL: [Grade; 7] = [
        Grade::Sss,
        Grade::Ss,
        Grade::S,
        Grade::A,
        Grade::B,
        Grade::C,
        Grade::D,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Grade::Sss => "SSS",
            Grade::Ss => "SS",
            Grade::S => "S",
            Grade::A => "A",
            Grade::B => "B",
            Grade::C => "C",
            Grade::D => "D",
        }
    }
}

/// Maps a 0..=10000 basis-point percentage to a grade.
///
/// SSS is intentionally hard: 95% and above. The other levels then step down
/// by ten points, and D is anything below 50%.
pub fn grade_for_percentage_bp(percentage_bp: u16) -> Grade {
    match percentage_bp {
        9500.. => Grade::Sss,
        9000..=9499 => Grade::Ss,
        8000..=8999 => Grade::S,
        7000..=7999 => Grade::A,
        6000..=6999 => Grade::B,
        5000..=5999 => Grade::C,
        _ => Grade::D,
    }
}

/// One point on the reference pitch track.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PitchPoint {
    pub position_ms: u64,
    pub hz: Option<f32>,
}

/// One timed lyric line, as supplied by the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineRange {
    pub index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// A line after overlap clipping and pitch validation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScoreLine {
    pub index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub scorable: bool,
    /// Number of 100 ms windows with pitched reference inside this line.
    pub reference_windows: u32,
}

/// The immutable plan for one take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScorePlan {
    pub lines: Vec<ScoreLine>,
    pub max_points: u32,
}

impl ScorePlan {
    pub fn scorable_lines(&self) -> usize {
        self.lines.iter().filter(|line| line.scorable).count()
    }
}

/// One pitch observation aligned to the song position.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PitchSample {
    /// Song position the microphone pitch belongs to, after latency
    /// compensation. Position 0 is the start of the song.
    pub position_ms: u64,
    /// Guide pitch at the same song position.
    pub reference_hz: Option<f32>,
    /// Microphone fundamental, when one was detected.
    pub mic_hz: Option<f32>,
    /// Microphone RMS for the same window. Used only for coverage.
    pub mic_rms: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineState {
    Invalid,
    #[default]
    Pending,
    Active,
    Scored,
    Missed,
}

/// One line as the UI sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineResult {
    pub index: usize,
    /// 0..=100.
    pub points: u8,
    /// 0..=1000, only over pitched/voiced windows.
    pub pitch: u16,
    /// 0..=1000; `None` when the line has no usable rhythm reference.
    pub rhythm: Option<u16>,
    /// 0..=1000.
    pub coverage: u16,
    pub state: LineState,
}

/// The complete result of one take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreSummary {
    pub points: u32,
    pub max_points: u32,
    pub percentage_bp: u16,
    pub grade: Grade,
    pub lines: Vec<LineResult>,
}

impl ScoreSummary {
    pub fn unscored() -> Self {
        Self {
            points: 0,
            max_points: 0,
            percentage_bp: 0,
            grade: Grade::D,
            lines: Vec::new(),
        }
    }

    pub fn percentage(&self) -> f32 {
        self.percentage_bp as f32 / 100.0
    }
}

impl Default for ScoreSummary {
    fn default() -> Self {
        Self::unscored()
    }
}

/// Builds the plan for one take.
///
/// Inputs are sorted defensively and overlap-clipped. A line is scorable when
/// the reference track has at least [`MIN_LINE_VOICED_MS`] of pitched samples
/// inside it. The reference track is expected to be the engine's 10 Hz track.
pub fn build_plan(lines: &[LineRange], reference: &[PitchPoint]) -> ScorePlan {
    let mut ranges: Vec<LineRange> = lines
        .iter()
        .copied()
        .filter(|line| line.end_ms > line.start_ms)
        .collect();
    ranges.sort_by_key(|line| (line.start_ms, line.index));

    for index in 0..ranges.len() {
        if let Some(next) = ranges.get(index + 1)
            && ranges[index].end_ms > next.start_ms
        {
            ranges[index].end_ms = next.start_ms;
        }
    }
    ranges.retain(|line| line.end_ms > line.start_ms);

    let mut score_lines = Vec::with_capacity(ranges.len());
    let mut max_points = 0;
    for line in ranges {
        let voiced_points = reference
            .iter()
            .filter(|point| {
                point.position_ms >= line.start_ms
                    && point.position_ms < line.end_ms
                    && point.hz.is_some()
            })
            .count() as u64;
        // The reference track publishes one point every 100 ms.
        let voiced_ms = voiced_points.saturating_mul(WINDOW_MS);
        let scorable = voiced_ms >= MIN_LINE_VOICED_MS;
        if scorable {
            max_points += LINE_POINTS as u32;
        }
        score_lines.push(ScoreLine {
            index: line.index,
            start_ms: line.start_ms,
            end_ms: line.end_ms,
            scorable,
            reference_windows: voiced_points as u32,
        });
    }

    ScorePlan {
        lines: score_lines,
        max_points,
    }
}

/// Estimates one global octave offset for a take.
///
/// Candidates are full octaves only. Requiring a consistent offset across the
/// whole take keeps a single wrong note near an octave boundary from being
/// rewarded as "octave-equivalent".
pub fn estimate_octave_offset(samples: &[(f32, f32)]) -> i32 {
    let pairs: Vec<(f32, f32)> = samples
        .iter()
        .copied()
        .filter(|(reference, mic)| {
            *reference > 0.0 && *mic > 0.0 && reference.is_finite() && mic.is_finite()
        })
        .collect();
    if pairs.len() < 50 {
        return 0;
    }

    let mut best_offset = 0i32;
    let mut best_median = f32::MAX;
    for offset in [-24i32, -12, 0, 12, 24] {
        let mut errors: Vec<f32> = pairs
            .iter()
            .map(|(reference, mic)| {
                let difference =
                    frequency_to_semitone(*mic) - frequency_to_semitone(*reference) - offset as f32;
                difference.abs() * 100.0
            })
            .collect();
        errors.sort_by(f32::total_cmp);
        let median = median_sorted(&errors);
        let better = median < best_median - 1e-4
            || ((median - best_median).abs() <= 1e-4 && offset.abs() < best_offset.abs());
        if better {
            best_offset = offset;
            best_median = median;
        }
    }
    best_offset
}

/// Maps points and maximum points to 0..=10000 basis points.
pub fn percentage_bp(points: u32, max_points: u32) -> u16 {
    if max_points == 0 {
        return 0;
    }
    ((points as u64 * 10_000 + max_points as u64 / 2) / max_points as u64) as u16
}

/// Pitch quality for one window, 0..=1.
pub fn window_quality(error_cents: f32) -> f32 {
    if !error_cents.is_finite() {
        return 0.0;
    }
    let span = ZERO_CENTS - FULL_CREDIT_CENTS;
    let t = ((error_cents - FULL_CREDIT_CENTS) / span).clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Debug, Default)]
struct LineAccum {
    windows: Vec<ScoreWindow>,
    rhythm: Option<f32>,
    state: LineState,
}

#[derive(Clone, Debug)]
struct ScoreWindow {
    reference_semitone: f32,
    reference_range: f32,
    /// Sorted microphone semitones, when the microphone produced a pitch.
    mic_semitones: Vec<f32>,
    voiced: bool,
}

#[derive(Clone, Debug, Default)]
struct WindowBuild {
    bucket: u64,
    reference_semitones: Vec<f32>,
    mic_semitones: Vec<f32>,
    voiced: bool,
}

/// Live and final scoring state for one take.
#[derive(Clone, Debug)]
pub struct Scoreboard {
    plan: ScorePlan,
    lines: Vec<LineAccum>,
    active: Option<usize>,
    current: Option<WindowBuild>,
    octave_offset: i32,
    last_position_ms: u64,
    last_committed: Option<usize>,
    finished: bool,
    windows_since_offset: u32,
}

impl Scoreboard {
    pub fn new(plan: ScorePlan) -> Self {
        let lines = plan
            .lines
            .iter()
            .map(|line| LineAccum {
                windows: Vec::new(),
                rhythm: None,
                state: if line.scorable {
                    LineState::Pending
                } else {
                    LineState::Invalid
                },
            })
            .collect();
        Self {
            plan,
            lines,
            active: None,
            current: None,
            octave_offset: 0,
            last_position_ms: 0,
            last_committed: None,
            finished: false,
            windows_since_offset: 0,
        }
    }

    pub fn plan(&self) -> &ScorePlan {
        &self.plan
    }

    pub fn octave_offset(&self) -> i32 {
        self.octave_offset
    }

    pub fn set_octave_offset(&mut self, offset: i32) {
        self.octave_offset = offset;
    }

    pub fn active_line(&self) -> Option<usize> {
        self.active.map(|index| self.plan.lines[index].index)
    }

    /// Flushes the partially filled 100 ms window. The live engine calls this
    /// at line boundaries; tests call it before reading a non-final summary.
    pub fn flush(&mut self) {
        self.flush_window();
    }

    pub fn take_last_committed(&mut self) -> Option<usize> {
        self.last_committed.take()
    }

    pub fn line(&self, original_index: usize) -> Option<ScoreLine> {
        self.plan
            .lines
            .iter()
            .copied()
            .find(|line| line.index == original_index)
    }

    /// Feeds one pitch observation. The scoreboard aggregates observations
    /// into 100 ms windows and commits the previous line when the position
    /// crosses into the next one.
    pub fn observe(&mut self, sample: PitchSample) {
        if self.finished {
            return;
        }
        let next_line = self.line_index_at(sample.position_ms);
        if next_line != self.active {
            self.flush_window();
            if let Some(previous) = self.active {
                self.commit_line(previous);
            }
            self.active = next_line;
            if let Some(index) = next_line {
                // Re-entering a line (resume/seek) starts it from scratch.
                self.lines[index].windows.clear();
                self.lines[index].rhythm = None;
                self.lines[index].state = LineState::Active;
            }
        }

        self.last_position_ms = sample.position_ms;
        if self.active.is_none() {
            return;
        }

        let bucket = sample.position_ms / WINDOW_MS;
        if self
            .current
            .as_ref()
            .is_some_and(|window| window.bucket != bucket)
        {
            self.flush_window();
        }
        if self.current.is_none() {
            self.current = Some(WindowBuild {
                bucket,
                ..WindowBuild::default()
            });
        }
        let window = self
            .current
            .as_mut()
            .expect("window was just inserted for the active line");
        if let Some(reference) = sample.reference_hz {
            window
                .reference_semitones
                .push(frequency_to_semitone(reference));
        }
        if sample.mic_hz.is_some() || sample.mic_rms >= MIC_RMS_GATE {
            window.voiced = true;
        }
        if let Some(mic) = sample.mic_hz {
            window.mic_semitones.push(frequency_to_semitone(mic));
        }
    }

    /// Sets the rhythm quality (0..=1) for one lyric line. A `None` means the
    /// line has no usable rhythm reference and its points fall back to pitch.
    pub fn set_line_rhythm(&mut self, original_index: usize, rhythm: Option<f32>) {
        let Some(index) = self
            .plan
            .lines
            .iter()
            .position(|line| line.index == original_index)
        else {
            return;
        };
        self.lines[index].rhythm = rhythm.map(|value| value.clamp(0.0, 1.0));
    }

    /// Applies a seek while singing. Lines ending before the target are kept;
    /// lines crossed by a forward seek become missed; lines at/after the target
    /// are cleared so they can be sung again.
    pub fn seek(&mut self, target_ms: u64) {
        if self.finished {
            return;
        }
        let old_position = self.last_position_ms;
        self.flush_window();
        if let Some(index) = self.active.take()
            && self.plan.lines[index].end_ms <= target_ms
        {
            self.commit_line(index);
        }
        self.current = None;
        self.last_committed = None;
        self.last_position_ms = target_ms;

        for (index, line) in self.plan.lines.iter().enumerate() {
            if line.end_ms <= target_ms {
                if line.start_ms >= old_position
                    && line.end_ms <= target_ms
                    && matches!(self.lines[index].state, LineState::Pending)
                {
                    self.lines[index].state = LineState::Missed;
                }
            } else {
                self.lines[index].windows.clear();
                self.lines[index].rhythm = None;
                self.lines[index].state = if line.scorable {
                    LineState::Pending
                } else {
                    LineState::Invalid
                };
            }
        }
    }

    /// Resets the line containing `position_ms` and everything after it.
    pub fn resume_at_position(&mut self, position_ms: u64) {
        let original_index = self
            .plan
            .lines
            .iter()
            .find(|line| line.end_ms > position_ms)
            .map(|line| line.index)
            .unwrap_or(usize::MAX);
        self.resume_at(original_index);
    }

    /// Resets the line at `original_index` and everything after it. Used when
    /// resuming after a pause: earlier lines keep their scores.
    pub fn resume_at(&mut self, original_index: usize) {
        if self.finished {
            return;
        }
        self.flush_window();
        if let Some(index) = self.active.take()
            && self.plan.lines[index].index < original_index
        {
            self.commit_line(index);
        }
        self.current = None;
        self.last_committed = None;
        for (index, line) in self.plan.lines.iter().enumerate() {
            if line.index >= original_index {
                self.lines[index].windows.clear();
                self.lines[index].rhythm = None;
                self.lines[index].state = if line.scorable {
                    LineState::Pending
                } else {
                    LineState::Invalid
                };
            }
        }
    }

    /// Commits the active line and marks every remaining line as missed.
    pub fn finish(&mut self) -> ScoreSummary {
        if !self.finished {
            self.flush_window();
            if let Some(previous) = self.active.take() {
                self.commit_line(previous);
            }
            for (index, line) in self.plan.lines.iter().enumerate() {
                if line.scorable
                    && matches!(
                        self.lines[index].state,
                        LineState::Pending | LineState::Active
                    )
                {
                    self.lines[index].state = LineState::Missed;
                }
            }
            self.finished = true;
            self.refresh_octave_offset();
        }
        self.summary()
    }

    pub fn summary(&self) -> ScoreSummary {
        let mut points = 0u32;
        let lines: Vec<LineResult> = self
            .plan
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let result = self.line_result(index, line);
                points += result.points as u32;
                result
            })
            .collect();
        let max_points = self.plan.max_points;
        let percentage_bp = percentage_bp(points, max_points);
        ScoreSummary {
            points,
            max_points,
            percentage_bp,
            grade: grade_for_percentage_bp(percentage_bp),
            lines,
        }
    }

    fn line_result(&self, plan_index: usize, line: &ScoreLine) -> LineResult {
        let accum = &self.lines[plan_index];
        if !line.scorable || matches!(accum.state, LineState::Invalid) {
            return LineResult {
                index: line.index,
                points: 0,
                pitch: 0,
                rhythm: None,
                coverage: 0,
                state: LineState::Invalid,
            };
        }
        if accum.windows.is_empty() {
            return LineResult {
                index: line.index,
                points: 0,
                pitch: 0,
                rhythm: accum.rhythm.map(to_milli),
                coverage: 0,
                state: accum.state,
            };
        }

        let total = line.reference_windows.max(1) as f32;
        let voiced = accum.windows.iter().filter(|window| window.voiced).count() as f32;
        let coverage = (voiced / total).clamp(0.0, 1.0);

        let mut pitch_sum = 0.0;
        let mut pitch_windows = 0u32;
        for window in &accum.windows {
            if window.reference_range > 1.0 || window.mic_semitones.is_empty() {
                continue;
            }
            let mic = median_sorted(&window.mic_semitones);
            let error = (mic - window.reference_semitone - self.octave_offset as f32).abs() * 100.0;
            pitch_sum += window_quality(error);
            pitch_windows += 1;
        }
        let pitch = if pitch_windows > 0 {
            pitch_sum / pitch_windows as f32
        } else {
            0.0
        };
        let rhythm = accum.rhythm;
        let quality = coverage
            * match rhythm {
                Some(rhythm) => 0.70 * pitch + 0.30 * rhythm,
                None => pitch,
            };
        let points = (quality * 100.0).round().clamp(0.0, 100.0) as u8;

        LineResult {
            index: line.index,
            points,
            pitch: to_milli(pitch),
            rhythm: rhythm.map(to_milli),
            coverage: to_milli(coverage),
            state: accum.state,
        }
    }

    fn line_index_at(&self, position_ms: u64) -> Option<usize> {
        let index = self
            .plan
            .lines
            .partition_point(|line| line.start_ms <= position_ms);
        let candidate = index.checked_sub(1)?;
        let line = self.plan.lines.get(candidate)?;
        (line.scorable && position_ms < line.end_ms).then_some(candidate)
    }

    fn flush_window(&mut self) {
        let Some(window) = self.current.take() else {
            return;
        };
        let Some(index) = self.active else {
            return;
        };
        if window.reference_semitones.is_empty() {
            return;
        }

        let mut references = window.reference_semitones;
        references.sort_by(f32::total_cmp);
        let reference_semitone = median_sorted(&references);
        let reference_range = references.last().copied().unwrap_or(reference_semitone)
            - references.first().copied().unwrap_or(reference_semitone);

        let mut mic_semitones = window.mic_semitones;
        mic_semitones.sort_by(f32::total_cmp);

        self.lines[index].windows.push(ScoreWindow {
            reference_semitone,
            reference_range,
            mic_semitones,
            voiced: window.voiced,
        });
        self.windows_since_offset += 1;
        if self.windows_since_offset >= 50 {
            self.windows_since_offset = 0;
            self.refresh_octave_offset();
        }
    }

    fn commit_line(&mut self, index: usize) {
        let accum = &mut self.lines[index];
        accum.state = if accum.windows.iter().any(|window| window.voiced) {
            LineState::Scored
        } else {
            LineState::Missed
        };
        self.last_committed = Some(self.plan.lines[index].index);
    }

    fn refresh_octave_offset(&mut self) {
        let samples: Vec<(f32, f32)> = self
            .lines
            .iter()
            .flat_map(|line| line.windows.iter())
            .filter(|window| window.reference_range <= 1.0 && !window.mic_semitones.is_empty())
            .map(|window| {
                (
                    semitone_to_hz(window.reference_semitone),
                    semitone_to_hz(median_sorted(&window.mic_semitones)),
                )
            })
            .collect();
        self.octave_offset = estimate_octave_offset(&samples);
    }
}

fn to_milli(value: f32) -> u16 {
    (value.clamp(0.0, 1.0) * 1000.0).round() as u16
}

fn semitone_to_hz(semitone: f32) -> f32 {
    440.0 * 2.0_f32.powf((semitone - 69.0) / 12.0)
}

fn median_sorted(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[middle - 1] + values[middle]) * 0.5
    } else {
        values[middle]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_line(start_ms: u64, end_ms: u64, hz: f32) -> Vec<PitchPoint> {
        (start_ms..end_ms)
            .step_by(WINDOW_MS as usize)
            .map(|position_ms| PitchPoint {
                position_ms,
                hz: Some(hz),
            })
            .collect()
    }

    fn sample(position_ms: u64, reference_hz: f32, mic_hz: Option<f32>) -> PitchSample {
        PitchSample {
            position_ms,
            reference_hz: Some(reference_hz),
            mic_hz,
            mic_rms: if mic_hz.is_some() { 0.05 } else { 0.0 },
        }
    }

    fn feed_line(
        board: &mut Scoreboard,
        start_ms: u64,
        end_ms: u64,
        reference_hz: f32,
        mic_hz: Option<f32>,
    ) {
        for position_ms in (start_ms..end_ms).step_by(50) {
            board.observe(sample(position_ms, reference_hz, mic_hz));
        }
    }

    fn three_line_plan() -> ScorePlan {
        let ranges = [
            LineRange {
                index: 0,
                start_ms: 0,
                end_ms: 1_000,
            },
            LineRange {
                index: 1,
                start_ms: 1_000,
                end_ms: 2_000,
            },
            LineRange {
                index: 2,
                start_ms: 2_000,
                end_ms: 3_000,
            },
        ];
        let mut reference = Vec::new();
        for range in &ranges {
            reference.extend(reference_line(range.start_ms, range.end_ms, 220.0));
        }
        build_plan(&ranges, &reference)
    }

    fn board() -> Scoreboard {
        Scoreboard::new(three_line_plan())
    }

    #[test]
    fn grades_step_at_the_documented_boundaries() {
        assert_eq!(grade_for_percentage_bp(10_000), Grade::Sss);
        assert_eq!(grade_for_percentage_bp(9_500), Grade::Sss);
        assert_eq!(grade_for_percentage_bp(9_499), Grade::Ss);
        assert_eq!(grade_for_percentage_bp(9_000), Grade::Ss);
        assert_eq!(grade_for_percentage_bp(8_999), Grade::S);
        assert_eq!(grade_for_percentage_bp(8_000), Grade::S);
        assert_eq!(grade_for_percentage_bp(7_999), Grade::A);
        assert_eq!(grade_for_percentage_bp(7_000), Grade::A);
        assert_eq!(grade_for_percentage_bp(6_999), Grade::B);
        assert_eq!(grade_for_percentage_bp(6_000), Grade::B);
        assert_eq!(grade_for_percentage_bp(5_999), Grade::C);
        assert_eq!(grade_for_percentage_bp(5_000), Grade::C);
        assert_eq!(grade_for_percentage_bp(4_999), Grade::D);
        assert_eq!(grade_for_percentage_bp(0), Grade::D);
    }

    #[test]
    fn plan_counts_only_lines_with_enough_pitch() {
        let lines = [
            LineRange {
                index: 0,
                start_ms: 0,
                end_ms: 1_000,
            },
            LineRange {
                index: 1,
                start_ms: 1_000,
                end_ms: 2_000,
            },
            LineRange {
                index: 2,
                start_ms: 2_000,
                end_ms: 3_000,
            },
        ];
        let reference = [
            PitchPoint {
                position_ms: 100,
                hz: Some(220.0),
            },
            PitchPoint {
                position_ms: 200,
                hz: Some(220.0),
            },
            // Line 1 is silent.
            PitchPoint {
                position_ms: 2_100,
                hz: Some(220.0),
            },
            PitchPoint {
                position_ms: 2_200,
                hz: Some(220.0),
            },
        ];
        let plan = build_plan(&lines, &reference);
        assert_eq!(plan.scorable_lines(), 2);
        assert_eq!(plan.max_points, 200);
        assert!(!plan.lines[1].scorable);
        assert_eq!(plan.lines[2].index, 2);
    }

    #[test]
    fn plan_clips_overlaps_and_drops_empty_ranges() {
        let lines = [
            LineRange {
                index: 3,
                start_ms: 1_000,
                end_ms: 2_000,
            },
            LineRange {
                index: 1,
                start_ms: 0,
                end_ms: 1_500,
            },
            LineRange {
                index: 2,
                start_ms: 2_000,
                end_ms: 2_000,
            },
        ];
        let reference = [0, 100, 200, 900, 1_000, 1_100, 1_200, 1_900]
            .into_iter()
            .map(|position_ms| PitchPoint {
                position_ms,
                hz: Some(220.0),
            })
            .collect::<Vec<_>>();
        let plan = build_plan(&lines, &reference);
        assert_eq!(plan.lines.len(), 2);
        assert_eq!(plan.lines[0].index, 1);
        assert_eq!(plan.lines[0].end_ms, 1_000);
        assert_eq!(plan.lines[1].index, 3);
        assert_eq!(plan.lines[1].start_ms, 1_000);
    }

    #[test]
    fn octave_offset_requires_a_consistent_shift() {
        let pairs: Vec<(f32, f32)> = (0..60).map(|_| (220.0, 110.0)).collect();
        assert_eq!(estimate_octave_offset(&pairs), -12);

        let pairs: Vec<(f32, f32)> = (0..60).map(|_| (220.0, 440.0)).collect();
        assert_eq!(estimate_octave_offset(&pairs), 12);

        let pairs: Vec<(f32, f32)> = (0..60).map(|_| (220.0, 220.0)).collect();
        assert_eq!(estimate_octave_offset(&pairs), 0);

        // Too few samples: take the neutral offset.
        assert_eq!(estimate_octave_offset(&[(220.0, 110.0); 10]), 0);
    }

    #[test]
    fn pitch_curve_is_strict_at_the_top_and_zero_at_300_cents() {
        assert!((window_quality(0.0) - 1.0).abs() < 1e-6);
        assert!(window_quality(60.0) > 0.999);
        assert!(window_quality(100.0) > 0.90);
        assert!(window_quality(200.0) < 0.40);
        assert_eq!(window_quality(300.0), 0.0);
        assert_eq!(window_quality(500.0), 0.0);
    }

    #[test]
    fn perfect_take_is_three_hundred_points() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        feed_line(&mut board, 1_000, 2_000, 220.0, Some(220.0));
        feed_line(&mut board, 2_000, 3_000, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.points, 300);
        assert_eq!(summary.max_points, 300);
        assert_eq!(summary.percentage_bp, 10_000);
        assert_eq!(summary.grade, Grade::Sss);
    }

    #[test]
    fn skipped_and_silent_lines_leave_their_points_unclaimed() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.points, 100);
        assert_eq!(summary.max_points, 300);
        assert_eq!(summary.percentage_bp, 3_333);
        assert_eq!(summary.grade, Grade::D);
        assert_eq!(summary.lines[1].state, LineState::Missed);
        assert_eq!(summary.lines[2].state, LineState::Missed);
    }

    #[test]
    fn rhythm_moves_a_line_between_seventy_and_one_hundred() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        board.flush();
        board.set_line_rhythm(0, Some(0.0));
        let summary = board.summary();
        assert_eq!(summary.lines[0].points, 70);

        board.set_line_rhythm(0, Some(1.0));
        let summary = board.summary();
        assert_eq!(summary.lines[0].points, 100);
    }

    #[test]
    fn missing_rhythm_falls_back_to_pitch_only() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        board.flush();
        board.set_line_rhythm(0, None);
        let summary = board.summary();
        assert_eq!(summary.lines[0].points, 100);
    }

    #[test]
    fn octave_shift_can_be_set_explicitly() {
        let mut board = board();
        board.set_octave_offset(-12);
        feed_line(&mut board, 0, 1_000, 220.0, Some(110.0));
        board.flush();
        let summary = board.summary();
        assert_eq!(summary.lines[0].points, 100);
    }

    #[test]
    fn half_coverage_halves_the_line() {
        let mut board = board();
        feed_line(&mut board, 0, 500, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.lines[0].points, 50);
        assert_eq!(summary.lines[0].coverage, 500);
        assert_eq!(summary.lines[0].state, LineState::Scored);
    }

    #[test]
    fn wrong_pitch_still_gets_rhythm_credit() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(311.13));
        board.flush();
        board.set_line_rhythm(0, Some(1.0));
        let summary = board.summary();
        assert_eq!(summary.lines[0].points, 30);
        assert_eq!(summary.lines[0].pitch, 0);
    }

    #[test]
    fn seek_forward_marks_crossed_lines_missed_and_keeps_earlier_ones() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        board.seek(1_500);
        feed_line(&mut board, 1_500, 2_000, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.points, 100 + 50);
        assert_eq!(summary.lines[0].state, LineState::Scored);
        assert_eq!(summary.lines[1].state, LineState::Scored);
    }

    #[test]
    fn seek_backward_clears_the_target_line_and_later_lines() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        feed_line(&mut board, 1_000, 2_000, 220.0, Some(220.0));
        board.seek(500);
        assert_eq!(board.summary().points, 0);
        feed_line(&mut board, 500, 1_000, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.points, 50);
    }

    #[test]
    fn resume_at_replaces_the_current_and_later_lines() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        feed_line(&mut board, 1_000, 2_000, 220.0, Some(220.0));
        board.resume_at(1);
        feed_line(&mut board, 1_000, 1_500, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.points, 100 + 50);
    }

    #[test]
    fn finish_marks_unreached_lines_missed() {
        let mut board = board();
        feed_line(&mut board, 0, 1_000, 220.0, Some(220.0));
        let summary = board.finish();
        assert_eq!(summary.lines[0].state, LineState::Scored);
        assert_eq!(summary.lines[1].state, LineState::Missed);
        assert_eq!(summary.lines[2].state, LineState::Missed);
    }

    #[test]
    fn invalid_plan_has_zero_max_and_a_d_grade() {
        let plan = build_plan(&[], &[]);
        let summary = Scoreboard::new(plan).finish();
        assert_eq!(summary.max_points, 0);
        assert_eq!(summary.grade, Grade::D);
        assert_eq!(summary.percentage_bp, 0);
    }
}
