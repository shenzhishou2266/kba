//! Lightweight onset detection and rhythm matching for scoring.
//!
//! This is deliberately simple: an RMS envelope with an adaptive positive
//! flux threshold. It is good at finding note attacks and consonants; it does
//! not try to separate simultaneous instruments or identify lyrics. The final
//! score still weights pitch at 70%, so a missed onset is a small penalty.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::mixer::Mix;
use crate::state::{Shared, lock};

/// One detected attack, in song position.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Onset {
    pub position_ms: u64,
    pub strength: f32,
}

const ENVELOPE_HOP_MS: u32 = 10;
const MIN_ONSET_GAP_MS: u64 = 70;

/// Detects onset candidates in a mono signal.
pub fn detect_onsets(samples: &[f32], sample_rate: u32) -> Vec<Onset> {
    if sample_rate == 0 || samples.is_empty() {
        return Vec::new();
    }
    let hop = envelope_hop(sample_rate);
    onsets_from_envelope(&rms_envelope(samples, hop))
}

/// Detects onset candidates in interleaved stereo without a full mono copy.
///
/// Each frame is folded as `(left + right) * 0.5` before squaring, so a guide
/// whose channels are in anti-phase cancels to silence instead of producing
/// phantom onsets.
///
/// Production loads go through [`analyze_onsets_cancellable`]; this direct
/// entry point exists only to cross-check the stereo results in tests.
#[cfg(test)]
pub fn detect_onsets_stereo(interleaved: &[f32], sample_rate: u32) -> Vec<Onset> {
    if sample_rate == 0 || interleaved.len() < 2 {
        return Vec::new();
    }
    let hop = envelope_hop(sample_rate);
    onsets_from_envelope(&stereo_rms_envelope(interleaved, hop))
}

/// Detects interleaved-stereo onsets, abandoning the analysis when `is_current`
/// turns false.
///
/// `is_current` is checked before the first block and once per `rate` frames
/// (about a second) afterwards, so a superseded load releases the whole-song
/// signal at the next block boundary instead of finishing the song.
pub fn analyze_onsets_cancellable<F>(
    interleaved: &[f32],
    sample_rate: u32,
    is_current: F,
) -> Option<Vec<Onset>>
where
    F: FnMut() -> bool,
{
    analyze_stereo_in_blocks(
        interleaved,
        sample_rate,
        (sample_rate as usize).max(1),
        is_current,
    )
}

fn envelope_hop(sample_rate: u32) -> usize {
    ((sample_rate as u64 * ENVELOPE_HOP_MS as u64) / 1000).max(1) as usize
}

/// One 10 ms RMS value per hop of a mono signal.
fn rms_envelope(samples: &[f32], hop: usize) -> Vec<f32> {
    let mut envelope = Vec::with_capacity(samples.len() / hop + 1);
    let mut index = 0;
    while index < samples.len() {
        let end = (index + hop).min(samples.len());
        let window = &samples[index..end];
        let mean_square =
            window.iter().map(|sample| sample * sample).sum::<f32>() / window.len() as f32;
        envelope.push(mean_square.sqrt());
        index = end;
    }
    envelope
}

/// Folds interleaved frames into a mono RMS envelope window by window.
///
/// This is the incremental form used both by [`detect_onsets_stereo`] and by
/// the cancellable analysis, which feeds it one block at a time. Window
/// boundaries stay aligned to the same hop the mono detector uses.
struct StereoEnvelope {
    hop: usize,
    sum_square: f32,
    frames_in_window: usize,
    values: Vec<f32>,
}

impl StereoEnvelope {
    fn with_capacity(hop: usize, frames: usize) -> Self {
        let hop = hop.max(1);
        Self {
            hop,
            sum_square: 0.0,
            frames_in_window: 0,
            values: Vec::with_capacity(frames / hop + 1),
        }
    }

    fn add_frames(&mut self, interleaved: &[f32], start: usize, end: usize) {
        for frame in start..end {
            let mono = (interleaved[frame * 2] + interleaved[frame * 2 + 1]) * 0.5;
            self.sum_square += mono * mono;
            self.frames_in_window += 1;
            if self.frames_in_window == self.hop {
                self.values.push((self.sum_square / self.hop as f32).sqrt());
                self.sum_square = 0.0;
                self.frames_in_window = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<f32> {
        if self.frames_in_window > 0 {
            self.values
                .push((self.sum_square / self.frames_in_window as f32).sqrt());
        }
        self.values
    }
}

#[cfg(test)]
fn stereo_rms_envelope(interleaved: &[f32], hop: usize) -> Vec<f32> {
    let frames = interleaved.len() / 2;
    let mut envelope = StereoEnvelope::with_capacity(hop, frames);
    envelope.add_frames(interleaved, 0, frames);
    envelope.finish()
}

/// Folds `block_frames` frames at a time, checking `is_current` between blocks.
fn analyze_stereo_in_blocks<F>(
    interleaved: &[f32],
    sample_rate: u32,
    block_frames: usize,
    mut is_current: F,
) -> Option<Vec<Onset>>
where
    F: FnMut() -> bool,
{
    if sample_rate == 0 || interleaved.len() < 2 {
        return Some(Vec::new());
    }
    let frames = interleaved.len() / 2;
    let block_frames = block_frames.max(1);
    let mut envelope = StereoEnvelope::with_capacity(envelope_hop(sample_rate), frames);
    if !is_current() {
        return None;
    }
    let mut index = 0;
    while index < frames {
        let end = (index + block_frames).min(frames);
        envelope.add_frames(interleaved, index, end);
        index = end;
        if !is_current() {
            return None;
        }
    }
    Some(onsets_from_envelope(&envelope.finish()))
}

/// Turns a 10 ms RMS envelope into onsets: positive flux, an adaptive
/// threshold, local peaks, then a minimum spacing.
fn onsets_from_envelope(envelope: &[f32]) -> Vec<Onset> {
    if envelope.len() < 3 {
        return Vec::new();
    }

    let flux: Vec<f32> = envelope
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let previous = if index == 0 { 0.0 } else { envelope[index - 1] };
            (value - previous).max(0.0)
        })
        .collect();
    let mean_flux = flux.iter().sum::<f32>() / flux.len() as f32;
    let threshold = (mean_flux * 2.0).max(0.004);

    let mut onsets = Vec::new();
    for index in 1..flux.len().saturating_sub(1) {
        let value = flux[index];
        if value < threshold {
            continue;
        }
        if value <= flux[index - 1] || value < flux[index + 1] {
            continue;
        }
        let position_ms = index as u64 * ENVELOPE_HOP_MS as u64;
        if let Some(previous) = onsets.last()
            && position_ms.saturating_sub(*previous) < MIN_ONSET_GAP_MS
        {
            continue;
        }
        onsets.push(position_ms);
    }

    onsets
        .into_iter()
        .map(|position_ms| {
            let index = (position_ms / ENVELOPE_HOP_MS as u64) as usize;
            Onset {
                position_ms,
                strength: flux.get(index).copied().unwrap_or(0.0),
            }
        })
        .collect()
}

/// Analyzes the guide's onsets on a worker so loading does not block on a
/// full-length mono downmix. `generation` prevents a superseded song from
/// publishing.
pub(crate) fn spawn_reference_onsets(
    shared: Arc<Shared>,
    mix: Arc<Mix>,
    rate: u32,
    generation: u64,
) {
    let Some(_) = mix.guide.as_ref() else {
        *lock(&shared.reference_onsets) = None;
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kba-reference-onsets".to_string())
        .spawn(move || {
            let Some(guide) = mix.guide.as_deref() else {
                return;
            };
            let Some(onsets) = analyze_onsets_cancellable(guide, rate, || {
                shared.reference_track_generation.load(Ordering::Acquire) == generation
            }) else {
                return;
            };
            if shared.reference_track_generation.load(Ordering::Acquire) == generation {
                *lock(&shared.reference_onsets) = Some(Arc::new(onsets));
            }
        });
}

/// Scores microphone onsets against reference onsets.
///
/// Each reference onset gets a tolerance derived from the distance to the next
/// reference onset (the note length). The average is returned as 0..=1.
/// `None` means the reference has no usable onsets for this line; the caller
/// then falls back to pitch-only scoring.
pub fn score_rhythm(reference: &[Onset], mic: &[Onset]) -> Option<f32> {
    if reference.is_empty() {
        return None;
    }
    let mut total = 0.0;
    for (index, reference_onset) in reference.iter().enumerate() {
        let note_len = reference
            .get(index + 1)
            .map(|next| next.position_ms.saturating_sub(reference_onset.position_ms))
            .unwrap_or(250)
            .max(80);
        let full = (note_len / 4).min(100).max(40);
        let half = (note_len / 3).min(160).max(80);
        let zero = (note_len / 2).min(250).max(120);

        let nearest = mic
            .iter()
            .map(|onset| onset.position_ms.abs_diff(reference_onset.position_ms))
            .min();
        let score = match nearest {
            Some(delta) if delta <= full => 1.0,
            Some(delta) if delta <= half => 0.6,
            Some(delta) if delta <= zero => 0.3,
            _ => 0.0,
        };
        total += score;
    }
    Some(total / reference.len() as f32)
}

/// Filters onsets to a half-open song-position range.
pub fn onsets_in_range(onsets: &[Onset], start_ms: u64, end_ms: u64) -> Vec<Onset> {
    onsets
        .iter()
        .copied()
        .filter(|onset| onset.position_ms >= start_ms && onset.position_ms < end_ms)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click_train(rate: u32, duration_ms: u64, clicks: &[u64]) -> Vec<f32> {
        let mut samples = vec![0.0f32; (rate as u64 * duration_ms / 1000) as usize];
        for &click_ms in clicks {
            let start = (rate as u64 * click_ms / 1000) as usize;
            let len = (rate as usize / 100).max(1); // 10 ms burst
            for offset in 0..len {
                if let Some(sample) = samples.get_mut(start + offset) {
                    *sample = 0.6;
                }
            }
        }
        samples
    }

    fn stereo_from_mono(samples: &[f32]) -> Vec<f32> {
        samples
            .iter()
            .flat_map(|&sample| [sample, sample])
            .collect()
    }

    fn onset(position_ms: u64) -> Onset {
        Onset {
            position_ms,
            strength: 1.0,
        }
    }

    #[test]
    fn detects_a_click_train() {
        let rate = 16_000;
        let samples = click_train(rate, 2_000, &[100, 600, 1_100, 1_600]);
        let onsets = detect_onsets(&samples, rate);
        assert!(!onsets.is_empty());
        for expected in [100, 600, 1_100, 1_600] {
            let nearest = onsets
                .iter()
                .map(|onset| onset.position_ms.abs_diff(expected))
                .min()
                .expect("at least one onset");
            assert!(nearest <= 30, "expected near {expected}, got {onsets:?}");
        }
    }

    #[test]
    fn silence_has_no_onsets() {
        assert!(detect_onsets(&vec![0.0; 4_000], 16_000).is_empty());
    }

    #[test]
    fn stereo_detector_matches_the_mono_downmix() {
        let rate = 16_000;
        let mono = click_train(rate, 2_000, &[100, 600, 1_100, 1_600]);
        let stereo = stereo_from_mono(&mono);
        let mono_onsets = detect_onsets(&mono, rate);
        assert!(!mono_onsets.is_empty());
        assert_eq!(detect_onsets_stereo(&stereo, rate), mono_onsets);
    }

    #[test]
    fn stereo_detector_folds_before_squaring() {
        let rate = 16_000;
        let mono = click_train(rate, 2_000, &[100, 600, 1_100, 1_600]);
        // Asymmetric channels: squaring each side before folding would see a
        // different energy than folding to mono first.
        let interleaved: Vec<f32> = mono
            .iter()
            .enumerate()
            .flat_map(|(index, &sample)| {
                let gain = if index % 2 == 0 { 1.9 } else { 0.1 };
                [sample * gain, sample * (2.0 - gain)]
            })
            .collect();
        let downmix: Vec<f32> = interleaved
            .chunks_exact(2)
            .map(|frame| (frame[0] + frame[1]) * 0.5)
            .collect();
        let stereo_onsets = detect_onsets_stereo(&interleaved, rate);
        assert!(!stereo_onsets.is_empty());
        assert_eq!(stereo_onsets, detect_onsets(&downmix, rate));
    }

    #[test]
    fn anti_phase_stereo_has_no_onsets() {
        let rate = 16_000;
        let mono = click_train(rate, 2_000, &[100, 600, 1_100, 1_600]);
        let interleaved: Vec<f32> = mono.iter().flat_map(|&sample| [sample, -sample]).collect();
        assert!(detect_onsets_stereo(&interleaved, rate).is_empty());
    }

    #[test]
    fn analysis_stops_at_the_next_block_when_the_generation_changes() {
        // A 1 s block: rate frames. Four blocks fit in this signal.
        let rate = 1_000;
        let mono = click_train(rate, 4_000, &[100, 1_100, 2_100, 3_100]);
        let stereo = stereo_from_mono(&mono);
        let mut checks = 0;
        let result = analyze_onsets_cancellable(&stereo, rate, || {
            checks += 1;
            checks < 2
        });
        assert!(result.is_none());
        // One pre-check plus one check after the single folded block.
        assert_eq!(checks, 2);
    }

    #[test]
    fn analysis_checks_before_the_first_block() {
        let rate = 16_000;
        let mono = click_train(rate, 1_000, &[100]);
        let stereo = stereo_from_mono(&mono);
        let mut checks = 0;
        let result = analyze_onsets_cancellable(&stereo, rate, || {
            checks += 1;
            false
        });
        assert!(result.is_none());
        assert_eq!(checks, 1);
    }

    #[test]
    fn analysis_returns_onsets_when_current() {
        let rate = 16_000;
        let mono = click_train(rate, 2_000, &[100, 600, 1_100, 1_600]);
        let stereo = stereo_from_mono(&mono);
        let analyzed =
            analyze_onsets_cancellable(&stereo, rate, || true).expect("analysis stays current");
        assert_eq!(analyzed, detect_onsets(&mono, rate));
    }

    #[test]
    fn aligned_onsets_score_one() {
        let reference = [onset(0), onset(500), onset(1_000)];
        let mic = [onset(0), onset(510), onset(990)];
        let score = score_rhythm(&reference, &mic).expect("reference has onsets");
        assert!(score > 0.99, "score = {score}");
    }

    #[test]
    fn late_onsets_lose_points() {
        let reference = [onset(0), onset(500), onset(1_000)];
        let mic = [onset(300), onset(800), onset(1_300)];
        let score = score_rhythm(&reference, &mic).expect("reference has onsets");
        assert!(score < 0.2, "score = {score}");
    }

    #[test]
    fn missing_mic_onsets_score_zero_but_still_return_a_rhythm_value() {
        let reference = [onset(0), onset(500)];
        assert_eq!(score_rhythm(&reference, &[]), Some(0.0));
    }

    #[test]
    fn no_reference_onsets_means_no_rhythm_dimension() {
        assert_eq!(score_rhythm(&[], &[onset(0)]), None);
    }
}
