//! Final rhythm pass over the recorded dry vocal.
//!
//! Pitch and coverage are already accumulated by the live [`Scoreboard`]. At
//! the end of a take this module only adds the rhythm component, which needs
//! the complete dry vocal. Re-running pitch detection over a four-minute take
//! here would block the control thread for seconds, so the live pitch windows
//! are reused instead.

use kba_core::scoring::{ScorePlan, Scoreboard};

use crate::rhythm::{Onset, detect_onsets, onsets_in_range, score_rhythm};

/// Adds per-line rhythm from the latency-compensated dry vocal.
///
/// `samples` starts at song frame `start_frame`. Lines with no recorded
/// samples keep `rhythm = None`; the scoreboard then falls back to pitch and
/// coverage for those lines.
pub(crate) fn add_rhythm(
    plan: &ScorePlan,
    reference_onsets: &[Onset],
    board: &mut Scoreboard,
    samples: &[f32],
    sample_rate: u32,
    start_frame: usize,
) {
    if sample_rate == 0 || samples.is_empty() {
        return;
    }
    for line in plan.lines.iter().filter(|line| line.scorable) {
        let line_start_frame = (line.start_ms * sample_rate as u64 / 1000) as usize;
        let line_end_frame = (line.end_ms * sample_rate as u64 / 1000) as usize;
        let line_start_frame = line_start_frame.max(start_frame);
        let line_end_frame = line_end_frame.min(start_frame + samples.len());
        if line_start_frame >= line_end_frame {
            continue;
        }

        let line_start_ms = line_start_frame as u64 * 1000 / sample_rate as u64;
        let line_end_ms = line_end_frame as u64 * 1000 / sample_rate as u64;
        let reference = onsets_in_range(reference_onsets, line_start_ms, line_end_ms);
        let line_samples = &samples[line_start_frame - start_frame..line_end_frame - start_frame];
        let mut mic = detect_onsets(line_samples, sample_rate);
        for onset in &mut mic {
            onset.position_ms = onset.position_ms.saturating_add(line_start_ms);
        }
        board.set_line_rhythm(line.index, score_rhythm(&reference, &mic));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kba_core::scoring::{LineRange, PitchPoint, PitchSample, build_plan};

    fn click_train(rate: u32, duration_ms: u64, clicks: &[u64]) -> Vec<f32> {
        let mut samples = vec![0.0f32; (rate as u64 * duration_ms / 1000) as usize];
        for &click_ms in clicks {
            let start = (rate as u64 * click_ms / 1000) as usize;
            let len = (rate as usize / 100).max(1);
            for offset in 0..len {
                if let Some(sample) = samples.get_mut(start + offset) {
                    *sample = 0.6;
                }
            }
        }
        samples
    }

    #[test]
    fn adds_rhythm_to_an_existing_scoreboard() {
        let rate = 8_000;
        let duration_ms = 2_000;
        let plan = build_plan(
            &[LineRange {
                index: 0,
                start_ms: 0,
                end_ms: duration_ms,
            }],
            &(0..20)
                .map(|index| PitchPoint {
                    position_ms: index * 100,
                    hz: Some(220.0),
                })
                .collect::<Vec<_>>(),
        );
        let mut board = Scoreboard::new(plan.clone());
        for position_ms in (0..duration_ms).step_by(50) {
            board.observe(PitchSample {
                position_ms,
                reference_hz: Some(220.0),
                mic_hz: Some(220.0),
                mic_rms: 0.05,
            });
        }
        let reference = [
            Onset {
                position_ms: 100,
                strength: 1.0,
            },
            Onset {
                position_ms: 1_100,
                strength: 1.0,
            },
        ];
        let samples = click_train(rate, duration_ms, &[100, 1_100]);
        add_rhythm(&plan, &reference, &mut board, &samples, rate, 0);
        let summary = board.finish();
        assert_eq!(summary.max_points, 100);
        assert!(summary.lines[0].rhythm.is_some());
        assert!(summary.lines[0].points >= 90);
    }
}
