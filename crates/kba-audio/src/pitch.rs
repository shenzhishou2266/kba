//! Pitch detection, reference-track analysis, and live scoring.
//!
//! The audio control thread samples the microphone and the guide mix on a
//! short tick and stores the smoothed results in `Shared`. The whole-song
//! reference track is analyzed once on a separate thread after loading.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::device::MicBuffer;
use crate::mixer::{Mix, pitch_ratio};
use crate::state::{ReferencePitchPoint, Shared, lock};

use kba_core::scoring::PitchSample;

pub(crate) const PITCH_WINDOW_SAMPLES: usize = 2048;
const PITCH_MIN_HZ: f32 = 80.0;
const PITCH_MAX_HZ: f32 = 1_000.0;
const PITCH_RMS_GATE: f32 = 0.005;
const PITCH_CLARITY_THRESHOLD: f32 = 0.2;
const PITCH_SMOOTHING: f32 = 0.55;
/// Keep the last detection for a few control ticks so short dropouts do not
/// make the graph blink.
const PITCH_HOLD_TICKS: u8 = 10;

/// Reusable working buffers for pitch detection. The control loop runs the
/// detector several times per second, so these are kept alive between calls
/// instead of allocating fresh vectors each time.
#[derive(Default)]
struct PitchScratch {
    window: Vec<f32>,
    difference: Vec<f32>,
    normalized: Vec<f32>,
}

#[derive(Default)]
pub(crate) struct PitchState {
    last_position_ms: u64,
    smoothed_reference: Option<f32>,
    smoothed_mic: Option<f32>,
    reference_hold: u8,
    mic_hold: u8,
    scratch: PitchScratch,
}

impl PitchState {
    pub(crate) fn reset(&mut self, shared: &Shared) {
        self.smoothed_reference = None;
        self.smoothed_mic = None;
        self.reference_hold = 0;
        self.mic_hold = 0;
        self.last_position_ms = position_ms(shared);
        store_pitch(&shared.mic_pitch_hz, None);
        store_pitch(&shared.reference_pitch_hz, None);
    }
}

fn position_ms(shared: &Shared) -> u64 {
    let rate = shared.sample_rate.load(Ordering::Relaxed);
    if rate == 0 {
        0
    } else {
        shared.cursor.load(Ordering::Relaxed) as u64 * 1000 / rate as u64
    }
}

pub(crate) fn store_pitch(slot: &AtomicU32, value: Option<f32>) {
    slot.store(value.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
}

fn hold_pitch(previous: Option<f32>, current: Option<f32>, hold: &mut u8) -> Option<f32> {
    match current {
        Some(current) => {
            *hold = PITCH_HOLD_TICKS;
            Some(
                previous
                    .map(|previous| previous * PITCH_SMOOTHING + current * (1.0 - PITCH_SMOOTHING))
                    .unwrap_or(current),
            )
        }
        None if *hold > 0 => {
            *hold -= 1;
            previous
        }
        None => None,
    }
}

fn reference_window_into(
    samples: &[f32],
    start: usize,
    count: usize,
    frames: usize,
    window: &mut Vec<f32>,
) -> bool {
    let Some(end) = start.checked_add(count) else {
        return false;
    };
    if count == 0 || end > frames {
        return false;
    }

    window.clear();
    window.reserve(count);
    for index in start..end {
        let offset = index * 2;
        let Some(&left) = samples.get(offset) else {
            return false;
        };
        let Some(&right) = samples.get(offset + 1) else {
            return false;
        };
        window.push((left + right) * 0.5);
    }
    true
}

/// YIN-style fundamental detector. It is only called from the audio control
/// thread (about 10 times per second), never from the real-time callback.
#[cfg(test)]
fn detect_pitch_hz(samples: &[f32], sample_rate: u32) -> Option<f32> {
    let mut difference = Vec::new();
    let mut normalized = Vec::new();
    detect_pitch_hz_with(samples, sample_rate, &mut difference, &mut normalized)
}

/// Scratch-taking detector. `difference` and `normalized` are reused across
/// calls, so steady-state detection does not allocate.
pub(crate) fn detect_pitch_hz_with(
    samples: &[f32],
    sample_rate: u32,
    difference: &mut Vec<f32>,
    normalized: &mut Vec<f32>,
) -> Option<f32> {
    if sample_rate == 0 || samples.len() < 512 {
        return None;
    }
    let rms =
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt();
    if rms < PITCH_RMS_GATE {
        return None;
    }

    let min_lag = ((sample_rate as f32 / PITCH_MAX_HZ) as usize).max(2);
    let max_lag = ((sample_rate as f32 / PITCH_MIN_HZ) as usize).min(samples.len() / 2);
    if max_lag <= min_lag {
        return None;
    }

    difference.clear();
    difference.reserve(max_lag + 1);
    difference.push(0.0_f32);
    for lag in 1..=max_lag {
        let sum = samples
            .iter()
            .zip(&samples[lag..])
            .fold(0.0_f32, |sum, (&left, &right)| {
                let delta = left - right;
                sum + delta * delta
            });
        difference.push(sum);
    }

    let mut running = 0.0_f32;
    normalized.clear();
    normalized.reserve(max_lag + 1);
    normalized.push(1.0_f32);
    for (lag, &sample) in difference.iter().enumerate().skip(1) {
        running += sample;
        let value = if running > f32::EPSILON {
            sample * lag as f32 / running
        } else {
            1.0
        };
        normalized.push(value);
    }

    let mut chosen = None;
    for lag in min_lag..=max_lag {
        if normalized[lag] < PITCH_CLARITY_THRESHOLD {
            let mut best = lag;
            while best < max_lag && normalized[best + 1] < normalized[best] {
                best += 1;
            }
            chosen = Some(best);
            break;
        }
    }

    let best = chosen.or_else(|| {
        let (lag, value) = (min_lag..=max_lag)
            .map(|lag| (lag, normalized[lag]))
            .min_by(|left, right| left.1.total_cmp(&right.1))?;
        (value < 0.35).then_some(lag)
    })?;

    let refined = if best > 1 && best < max_lag {
        let before = normalized[best - 1];
        let current = normalized[best];
        let after = normalized[best + 1];
        let denominator = before - 2.0 * current + after;
        if denominator.abs() > f32::EPSILON {
            let offset = 0.5 * (before - after) / denominator;
            best as f32 + offset.clamp(-1.0, 1.0)
        } else {
            best as f32
        }
    } else {
        best as f32
    };

    let hz = sample_rate as f32 / refined;
    (PITCH_MIN_HZ..=PITCH_MAX_HZ).contains(&hz).then_some(hz)
}

pub(crate) fn update_pitch(
    shared: &Shared,
    mix: &Mix,
    mic: &Mutex<MicBuffer>,
    state: &mut PitchState,
) -> Option<PitchSample> {
    let rate = shared.sample_rate.load(Ordering::Relaxed);
    let cursor = shared.cursor.load(Ordering::Relaxed);
    let current_ms = if rate == 0 {
        0
    } else {
        cursor as u64 * 1000 / rate as u64
    };

    if rate == 0 || !shared.playing.load(Ordering::Relaxed) {
        state.smoothed_reference = None;
        state.smoothed_mic = None;
        state.reference_hold = 0;
        state.mic_hold = 0;
        state.last_position_ms = current_ms;
        store_pitch(&shared.mic_pitch_hz, None);
        store_pitch(&shared.reference_pitch_hz, None);
        return None;
    }

    if shared.previewing.load(Ordering::Relaxed) {
        update_preview_pitch(shared, mix, state, rate, cursor, current_ms);
        return None;
    }

    if current_ms < state.last_position_ms
        || current_ms.saturating_sub(state.last_position_ms) > 500
    {
        state.smoothed_reference = None;
        state.smoothed_mic = None;
        state.reference_hold = 0;
        state.mic_hold = 0;
    }
    state.last_position_ms = current_ms;

    let reference_samples = mix.guide.as_deref().unwrap_or(&mix.instrumental);
    let is_guide = mix.guide.is_some();
    shared
        .pitch_reference_is_guide
        .store(is_guide, Ordering::Relaxed);

    let key_ratio = pitch_ratio(shared.key_shift.load(Ordering::Relaxed));
    let latency_ms = shared.mic_latency_ms.load(Ordering::Relaxed) as u64;
    let reference_hz = if shared.reference_track_ready.load(Ordering::Relaxed) {
        lock(&shared.reference_track)
            .as_ref()
            .and_then(|track| reference_pitch_at(track, current_ms.saturating_sub(latency_ms)))
            .map(|hz| hz * key_ratio)
    } else {
        let latency_frames = (rate as u64 * latency_ms / 1000) as usize;
        let reference_end = cursor.saturating_sub(latency_frames);
        let reference_start = reference_end.saturating_sub(PITCH_WINDOW_SAMPLES);
        if reference_window_into(
            reference_samples,
            reference_start,
            PITCH_WINDOW_SAMPLES,
            mix.frames,
            &mut state.scratch.window,
        ) {
            detect_pitch_hz_with(
                &state.scratch.window,
                rate,
                &mut state.scratch.difference,
                &mut state.scratch.normalized,
            )
            .map(|hz| hz * key_ratio)
        } else {
            None
        }
    };

    let mic_rate = shared.mic_sample_rate.load(Ordering::Relaxed);
    let mut mic_window_ready = false;
    let mic_hz = if mic_rate > 0 {
        match mic.try_lock() {
            Ok(buffer) if buffer.latest_into(PITCH_WINDOW_SAMPLES, &mut state.scratch.window) => {
                mic_window_ready = true;
                detect_pitch_hz_with(
                    &state.scratch.window,
                    mic_rate,
                    &mut state.scratch.difference,
                    &mut state.scratch.normalized,
                )
            }
            _ => None,
        }
    } else {
        None
    };
    let mic_rms = if mic_window_ready {
        let sum = state
            .scratch
            .window
            .iter()
            .map(|sample| sample * sample)
            .sum::<f32>();
        (sum / state.scratch.window.len().max(1) as f32).sqrt()
    } else {
        0.0
    };

    let reference = hold_pitch(
        state.smoothed_reference,
        reference_hz,
        &mut state.reference_hold,
    );
    state.smoothed_reference = reference;
    let mic = hold_pitch(state.smoothed_mic, mic_hz, &mut state.mic_hold);
    state.smoothed_mic = mic;
    store_pitch(&shared.reference_pitch_hz, state.smoothed_reference);
    store_pitch(&shared.mic_pitch_hz, state.smoothed_mic);

    // The microphone sample was sung in response to the guide heard one
    // round-trip earlier, so this is the song position it lines up with.
    let position_ms = current_ms.saturating_sub(latency_ms);
    shared
        .mic_pitch_position_ms
        .store(position_ms, Ordering::Relaxed);
    shared.mic_pitch_serial.fetch_add(1, Ordering::Relaxed);

    Some(PitchSample {
        position_ms,
        reference_hz: state.smoothed_reference,
        mic_hz: state.smoothed_mic,
        mic_rms,
    })
}

/// Pitch graph data while reviewing a take. The dry vocal has already been
/// latency-compensated, so it is read directly at the playhead; this also
/// makes scrolling back through the take rebuild the graph instead of
/// depending on points captured during the live performance.
fn update_preview_pitch(
    shared: &Shared,
    mix: &Mix,
    state: &mut PitchState,
    rate: u32,
    cursor: usize,
    current_ms: u64,
) {
    if current_ms < state.last_position_ms
        || current_ms.saturating_sub(state.last_position_ms) > 500
    {
        // A seek: drop smoothing but keep the take's final score.
        state.smoothed_reference = None;
        state.smoothed_mic = None;
        state.reference_hold = 0;
        state.mic_hold = 0;
    }
    state.last_position_ms = current_ms;

    let preview = lock(&shared.preview_source).clone();
    let mic_hz = preview.as_ref().and_then(|preview| {
        let relative = cursor.checked_sub(preview.start_frame)?;
        if relative >= preview.vocal.len() {
            return None;
        }
        let half = PITCH_WINDOW_SAMPLES / 2;
        let start = relative.saturating_sub(half);
        let end = (relative + half).min(preview.vocal.len());
        let window = preview.vocal.get(start..end)?;
        (window.len() >= 512)
            .then(|| {
                detect_pitch_hz_with(
                    window,
                    rate,
                    &mut state.scratch.difference,
                    &mut state.scratch.normalized,
                )
            })
            .flatten()
    });

    let key_ratio = pitch_ratio(shared.key_shift.load(Ordering::Relaxed));
    let reference_hz = if shared.reference_track_ready.load(Ordering::Relaxed) {
        lock(&shared.reference_track)
            .as_ref()
            .and_then(|track| reference_pitch_at(track, current_ms))
            .map(|hz| hz * key_ratio)
    } else {
        let reference_samples = mix.guide.as_deref().unwrap_or(&mix.instrumental);
        let half = PITCH_WINDOW_SAMPLES / 2;
        let start = cursor.saturating_sub(half);
        if reference_window_into(
            reference_samples,
            start,
            PITCH_WINDOW_SAMPLES,
            mix.frames,
            &mut state.scratch.window,
        ) {
            detect_pitch_hz_with(
                &state.scratch.window,
                rate,
                &mut state.scratch.difference,
                &mut state.scratch.normalized,
            )
            .map(|hz| hz * key_ratio)
        } else {
            None
        }
    };

    let reference = hold_pitch(
        state.smoothed_reference,
        reference_hz,
        &mut state.reference_hold,
    );
    state.smoothed_reference = reference;
    let mic = hold_pitch(state.smoothed_mic, mic_hz, &mut state.mic_hold);
    state.smoothed_mic = mic;
    store_pitch(&shared.reference_pitch_hz, state.smoothed_reference);
    store_pitch(&shared.mic_pitch_hz, state.smoothed_mic);
    shared
        .mic_pitch_position_ms
        .store(current_ms, Ordering::Relaxed);
    shared.mic_pitch_serial.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn reference_pitch_at(track: &[ReferencePitchPoint], position_ms: u64) -> Option<f32> {
    if track.is_empty() {
        return None;
    }
    let index = track.partition_point(|point| point.position_ms < position_ms);
    let best = match (index.checked_sub(1), track.get(index)) {
        (Some(previous), Some(next)) => {
            if position_ms.saturating_sub(track[previous].position_ms)
                <= next.position_ms.saturating_sub(position_ms)
            {
                previous
            } else {
                index
            }
        }
        (Some(previous), None) => previous,
        (None, Some(_)) => index,
        (None, None) => return None,
    };
    track[best].hz
}

pub(crate) fn invalidate_reference_track(shared: &Shared) -> u64 {
    let generation = shared
        .reference_track_generation
        .fetch_add(1, Ordering::SeqCst)
        + 1;
    *lock(&shared.reference_track) = None;
    shared.reference_track_ready.store(false, Ordering::Relaxed);
    generation
}

/// Analyze one contiguous slice of the song's window centers. `None` means a
/// newer reference-track request replaced this one while the slice ran.
fn build_reference_points(
    reference: &[f32],
    frames: usize,
    rate: u32,
    centers: &[usize],
    shared: &Shared,
    generation: u64,
) -> Option<Vec<ReferencePitchPoint>> {
    let half = PITCH_WINDOW_SAMPLES / 2;
    let mut scratch = PitchScratch::default();
    let mut points = Vec::with_capacity(centers.len());
    for (index, &center) in centers.iter().enumerate() {
        if index % 32 == 0
            && shared.reference_track_generation.load(Ordering::Relaxed) != generation
        {
            return None;
        }
        let start = center - half;
        if reference_window_into(
            reference,
            start,
            PITCH_WINDOW_SAMPLES,
            frames,
            &mut scratch.window,
        ) {
            points.push(ReferencePitchPoint {
                position_ms: center as u64 * 1000 / rate as u64,
                hz: detect_pitch_hz_with(
                    &scratch.window,
                    rate,
                    &mut scratch.difference,
                    &mut scratch.normalized,
                ),
            });
        }
    }
    Some(points)
}

fn build_reference_track(
    shared: &Shared,
    mix: &Mix,
    rate: u32,
    generation: u64,
) -> Vec<ReferencePitchPoint> {
    let reference = mix.guide.as_deref().unwrap_or(&mix.instrumental);
    let frames = mix.frames;
    if rate == 0 || frames <= PITCH_WINDOW_SAMPLES {
        return Vec::new();
    }

    let hop = (rate as usize / 10).max(1);
    let half = PITCH_WINDOW_SAMPLES / 2;
    let mut centers = Vec::with_capacity(frames / hop + 1);
    let mut center = half;
    while center + (PITCH_WINDOW_SAMPLES - half) <= frames {
        centers.push(center);
        center += hop;
    }
    if centers.is_empty() {
        return Vec::new();
    }

    // Split the windows across cores; each worker owns its scratch and writes
    // its slice's points, which are stitched back in song order below.
    let threads = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .clamp(1, centers.len());
    let chunk_size = centers.len().div_ceil(threads);

    let chunks: Vec<Option<Vec<ReferencePitchPoint>>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(centers.len() / chunk_size + 1);
        for chunk in centers.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                build_reference_points(reference, frames, rate, chunk, shared, generation)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(None))
            .collect()
    });

    if shared.reference_track_generation.load(Ordering::Relaxed) != generation {
        return Vec::new();
    }

    let mut points = Vec::with_capacity(centers.len());
    for chunk in chunks {
        match chunk {
            Some(mut part) => points.append(&mut part),
            None => return Vec::new(),
        }
    }
    points
}

pub(crate) fn spawn_reference_track(
    shared: Arc<Shared>,
    mix: Arc<Mix>,
    rate: u32,
    generation: u64,
) {
    let _ = std::thread::Builder::new()
        .name("kba-pitch-track".to_string())
        .spawn(move || {
            let track = build_reference_track(&shared, &mix, rate, generation);
            if shared.reference_track_generation.load(Ordering::SeqCst) == generation {
                *lock(&shared.reference_track) = Some(Arc::new(track));
                shared.reference_track_ready.store(true, Ordering::Relaxed);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frequency: f32, sample_rate: u32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                (std::f32::consts::TAU * frequency * index as f32 / sample_rate as f32).sin() * 0.4
            })
            .collect()
    }

    #[test]
    fn key_ratios_match_equal_temperament() {
        assert_eq!(pitch_ratio(0), 1.0);
        assert!((pitch_ratio(12) - 2.0).abs() < 1e-5);
        assert!((pitch_ratio(-12) - 0.5).abs() < 1e-5);
        assert!((pitch_ratio(7) - 1.498_307).abs() < 1e-4);
    }

    #[test]
    fn detects_a_clear_sine_pitch() {
        let rate = 48_000;
        let detected = detect_pitch_hz(&sine(220.0, rate, PITCH_WINDOW_SAMPLES), rate)
            .expect("220 Hz should be detectable");
        assert!((detected - 220.0).abs() < 4.0, "detected = {detected}");
    }

    #[test]
    fn silence_has_no_pitch() {
        let silence = vec![0.0_f32; PITCH_WINDOW_SAMPLES];
        assert_eq!(detect_pitch_hz(&silence, 48_000), None);
    }

    #[test]
    fn reference_track_lookup_uses_nearest_point() {
        let track = [
            ReferencePitchPoint {
                position_ms: 0,
                hz: None,
            },
            ReferencePitchPoint {
                position_ms: 100,
                hz: Some(220.0),
            },
            ReferencePitchPoint {
                position_ms: 200,
                hz: Some(440.0),
            },
        ];
        assert_eq!(reference_pitch_at(&track, 140), Some(220.0));
        assert_eq!(reference_pitch_at(&track, 160), Some(440.0));
    }

    #[test]
    fn builds_reference_track_from_a_sine_guide() {
        let rate = 48_000usize;
        let frames = rate;
        let samples: Vec<f32> = (0..frames)
            .flat_map(|index| {
                let sample =
                    (std::f32::consts::TAU * 220.0 * index as f32 / rate as f32).sin() * 0.4;
                [sample, sample]
            })
            .collect();
        let mix = Mix {
            instrumental: samples.clone(),
            guide: Some(samples),
            frames,
            pitch_window: Vec::new(),
        };
        let shared = Shared::default();
        let track = build_reference_track(&shared, &mix, rate as u32, 0);
        assert!(!track.is_empty());
        let detected = track.iter().find_map(|point| point.hz).expect("pitch");
        assert!((detected - 220.0).abs() < 5.0, "detected = {detected}");
    }

    #[test]
    fn scratch_reuse_matches_fresh_buffers() {
        let rate = 48_000;
        let signals = [
            sine(220.0, rate, PITCH_WINDOW_SAMPLES),
            sine(330.0, rate, PITCH_WINDOW_SAMPLES),
            sine(440.0, rate, PITCH_WINDOW_SAMPLES),
        ];
        let fresh: Vec<Option<f32>> = signals
            .iter()
            .map(|signal| detect_pitch_hz(signal, rate))
            .collect();

        let mut scratch = PitchScratch::default();
        for _ in 0..3 {
            for (signal, expected) in signals.iter().zip(&fresh) {
                let actual = detect_pitch_hz_with(
                    signal,
                    rate,
                    &mut scratch.difference,
                    &mut scratch.normalized,
                );
                assert_eq!(actual, *expected);
            }
        }
    }

    #[test]
    fn parallel_reference_track_matches_serial() {
        let rate = 16_000usize;
        let frames = rate;
        let samples: Vec<f32> = (0..frames)
            .flat_map(|index| {
                let sample =
                    (std::f32::consts::TAU * 220.0 * index as f32 / rate as f32).sin() * 0.4;
                [sample, sample]
            })
            .collect();
        let mix = Mix {
            instrumental: samples.clone(),
            guide: Some(samples.clone()),
            frames,
            pitch_window: Vec::new(),
        };
        let shared = Shared::default();

        let actual = build_reference_track(&shared, &mix, rate as u32, 0);

        let half = PITCH_WINDOW_SAMPLES / 2;
        let hop = (rate / 10).max(1);
        let mut expected = Vec::new();
        let mut center = half;
        while center + (PITCH_WINDOW_SAMPLES - half) <= frames {
            let start = center - half;
            let window: Vec<f32> = (start..start + PITCH_WINDOW_SAMPLES)
                .map(|index| (samples[index * 2] + samples[index * 2 + 1]) * 0.5)
                .collect();
            expected.push(ReferencePitchPoint {
                position_ms: center as u64 * 1000 / rate as u64,
                hz: detect_pitch_hz(&window, rate as u32),
            });
            center += hop;
        }

        assert!(!actual.is_empty());
        assert_eq!(actual, expected);
    }
}
