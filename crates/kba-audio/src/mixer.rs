//! Mixing and pitch shifting: the pure DSP core plus the real-time output
//! callback that feeds it.
//!
//! Everything here except `fill_output` is device-free and can be tested
//! offline. `fill_output` only adds device conversion, recording capture,
//! calibration clicks, and level metering around `mix_frame`.

use std::sync::Mutex;
use std::sync::atomic::Ordering;

use cpal::{FromSample, Sample};

use crate::device::MicBuffer;
use crate::latency::{click_frames, click_tone};
use crate::state::{LEVEL_COUNT, PreviewSource, Shared};

/// Granular pitch shifter grain size in frames (about 85 ms at 48 kHz).
/// Two Hann-windowed grains overlap by 50%; resampling each grain at the key
/// ratio changes pitch while the output timeline stays locked to the song.
pub(crate) const GRAIN_FRAMES: usize = 4096;
pub(crate) const GRAIN_HOP: usize = GRAIN_FRAMES / 2;

/// One decoded song: the backing plus an optional guide stem, already at the
/// output device's sample rate.
pub(crate) struct Mix {
    pub(crate) instrumental: Vec<f32>,
    pub(crate) guide: Option<Vec<f32>>,
    pub(crate) frames: usize,
    pub(crate) pitch_window: Vec<f32>,
}

/// Hann window used to cross-fade overlapping pitch-shifter grains.
pub(crate) fn hann_window() -> Vec<f32> {
    (0..GRAIN_FRAMES)
        .map(|index| {
            let phase = index as f32 / GRAIN_FRAMES as f32;
            0.5 - 0.5 * (std::f32::consts::TAU * phase).cos()
        })
        .collect()
}

/// How an interpolating read behaves outside the source frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    /// Reads outside the source are silent. Used by the pitch shifter, whose
    /// grains may reach past the end of the song.
    Silence,
    /// Reads past the end repeat the last frame. Used by the offline
    /// resamplers, which never sample before a real frame.
    HoldLast,
}

/// The single linear-interpolation implementation shared by the resamplers and
/// the pitch shifter. `stride` is the interleaved channel count and `channel`
/// picks one lane.
pub(crate) fn interpolate(
    samples: &[f32],
    frame_count: usize,
    stride: usize,
    channel: usize,
    position: f64,
    edge: Edge,
) -> f32 {
    if frame_count == 0 || position < 0.0 {
        return 0.0;
    }
    let frame = position.floor() as usize;
    let fraction = (position - frame as f64) as f32;
    let (first, second) = match edge {
        Edge::HoldLast => (frame.min(frame_count - 1), (frame + 1).min(frame_count - 1)),
        Edge::Silence => (frame, frame + 1),
    };
    let read = |index: usize| -> f32 {
        if index >= frame_count {
            0.0
        } else {
            samples
                .get(index * stride + channel)
                .copied()
                .unwrap_or(0.0)
        }
    };
    let current = read(first);
    let next = read(second);
    current + (next - current) * fraction
}

pub(crate) fn pitch_ratio(semitones: i32) -> f32 {
    if semitones == 0 {
        1.0
    } else {
        2.0_f32.powf(semitones as f32 / 12.0)
    }
}

pub(crate) fn interp_stereo(source: &[f32], position: f32, channel: usize) -> f32 {
    interpolate(
        source,
        source.len() / 2,
        2,
        channel,
        position as f64,
        Edge::Silence,
    )
}

/// One output frame of the granular pitch shifter. The output timeline stays
/// at `cursor`; overlapping grains read the source at `ratio` speed and are
/// cross-faded with a Hann window, so tempo is preserved while pitch changes.
pub(crate) fn shifted_stereo(
    source: &[f32],
    cursor: usize,
    ratio: f32,
    window: &[f32],
) -> (f32, f32) {
    if (ratio - 1.0).abs() < 0.0001 {
        let index = cursor * 2;
        return (
            source.get(index).copied().unwrap_or(0.0),
            source.get(index + 1).copied().unwrap_or(0.0),
        );
    }

    let base = cursor / GRAIN_HOP;
    let mut left = 0.0_f32;
    let mut right = 0.0_f32;
    let mut weight = 0.0_f32;

    for grain in base.saturating_sub(1)..=base {
        let start = grain * GRAIN_HOP;
        if cursor < start {
            continue;
        }
        let offset = cursor - start;
        if offset >= GRAIN_FRAMES {
            continue;
        }
        let Some(&window_value) = window.get(offset) else {
            continue;
        };
        let position = start as f32 + offset as f32 * ratio;
        left += interp_stereo(source, position, 0) * window_value;
        right += interp_stereo(source, position, 1) * window_value;
        weight += window_value;
    }

    if weight > 0.0 {
        (left / weight, right / weight)
    } else {
        (0.0, 0.0)
    }
}

/// Gains at or below this are treated as silent: the stem skips the pitch
/// shifter entirely. Chosen well above f32 rounding noise but far below any
/// audible gain, so a muted stem cannot produce a stray sample.
const GAIN_EPSILON: f32 = 1e-6;

/// Per-frame gains read from `Shared` once per output callback.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FrameGains {
    pub(crate) instrumental: f32,
    pub(crate) guide: f32,
    pub(crate) mic: f32,
    pub(crate) review_backing: f32,
    pub(crate) review_vocal: f32,
}

/// Mixes one stereo output frame. Pure: no atomics, no device, no allocation.
///
/// `preview` is `(source, ratio)` while reviewing a take; it selects the
/// backing-plus-dry-vocal mix instead of instrumental-plus-guide. `monitor`
/// adds the live microphone; the caller already excludes calibration runs.
pub(crate) fn mix_frame(
    mix: &Mix,
    cursor: usize,
    ratio: f32,
    preview: Option<(&PreviewSource, f32)>,
    gains: FrameGains,
    mic_sample: f32,
    monitor: bool,
) -> (f32, f32) {
    let mut left = 0.0_f32;
    let mut right = 0.0_f32;

    if let Some((preview, preview_ratio)) = preview {
        // Review mix: backing + recorded vocal only, matching the gains that
        // will be used when the take is saved. A muted stem skips the shifter.
        if gains.review_backing > GAIN_EPSILON {
            let (backing_left, backing_right) =
                shifted_stereo(&mix.instrumental, cursor, preview_ratio, &mix.pitch_window);
            left += backing_left * gains.review_backing;
            right += backing_right * gains.review_backing;
        }
        if gains.review_vocal > GAIN_EPSILON && cursor >= preview.start_frame {
            let relative = cursor - preview.start_frame;
            if let Some(vocal) = preview.vocal.get(relative) {
                left += *vocal * gains.review_vocal;
                right += *vocal * gains.review_vocal;
            }
        }
    } else {
        if gains.instrumental > GAIN_EPSILON {
            let (instrumental_left, instrumental_right) =
                shifted_stereo(&mix.instrumental, cursor, ratio, &mix.pitch_window);
            left += instrumental_left * gains.instrumental;
            right += instrumental_right * gains.instrumental;
        }

        if gains.guide > GAIN_EPSILON
            && let Some(guide) = mix.guide.as_ref()
        {
            let (guide_left, guide_right) = shifted_stereo(guide, cursor, ratio, &mix.pitch_window);
            left += guide_left * gains.guide;
            right += guide_right * gains.guide;
        }
    }

    if monitor && preview.is_none() {
        left += mic_sample * gains.mic;
        right += mic_sample * gains.mic;
    }

    (left, right)
}

/// Output callback: advances the playhead, captures the microphone, runs the
/// calibration click, and meters the result. Runs on the audio thread.
///
/// The microphone is read with one non-blocking `try_lock` per callback and
/// drained as a batch into `mic_stage`, so the lock is not held while the DSP
/// runs and the input callback is not blocked for the whole block.
pub(crate) fn fill_output<T>(
    data: &mut [T],
    channels: usize,
    shared: &Shared,
    mix: &Mix,
    mic: &Mutex<MicBuffer>,
    mic_stage: &mut Vec<f32>,
) where
    T: Sample + FromSample<f32>,
{
    let gains = FrameGains {
        instrumental: f32::from_bits(shared.instrumental_gain.load(Ordering::Relaxed)),
        guide: f32::from_bits(shared.guide_gain.load(Ordering::Relaxed)),
        mic: f32::from_bits(shared.mic_gain.load(Ordering::Relaxed)),
        review_backing: f32::from_bits(shared.review_backing_gain.load(Ordering::Relaxed)),
        review_vocal: f32::from_bits(shared.review_vocal_gain.load(Ordering::Relaxed)),
    };
    let key_shift = shared.key_shift.load(Ordering::Relaxed);
    let ratio = pitch_ratio(key_shift);
    let monitor = shared.mic_monitor.load(Ordering::Relaxed);
    let playing = shared.playing.load(Ordering::Relaxed);
    let total = mix.frames;
    let mut cursor = shared.cursor.load(Ordering::Relaxed);
    let frame_count = data.len().div_ceil(channels.max(1));

    // One batch drain per output callback. Missing samples are silence: holding
    // the previous sample for a whole block would put a DC step into the
    // recording and sound like a buzz. Queued samples stay in the ring for the
    // next callback, so a short underrun only costs that block's tail.
    mic_stage.clear();
    if let Ok(mut buffer) = mic.try_lock() {
        buffer.drain_into(frame_count, mic_stage);
    }

    let preview = if shared.previewing.load(Ordering::Relaxed) {
        shared
            .preview_source
            .try_lock()
            .ok()
            .and_then(|source| source.clone())
    } else {
        None
    };
    let preview_ratio = preview
        .as_ref()
        .map(|source| pitch_ratio(source.key_shift))
        .unwrap_or(1.0);
    let latency_test = shared.latency_test_running.load(Ordering::Relaxed);
    let sample_rate = shared.sample_rate.load(Ordering::Relaxed).max(1);
    let click_length = click_frames(sample_rate);
    let mut latency_countdown = shared.latency_test_countdown.load(Ordering::Relaxed);
    let mut latency_click_remaining = shared.latency_test_click_remaining.load(Ordering::Relaxed);
    let mut latency_clicked = shared.latency_test_clicked.load(Ordering::Relaxed);
    let mut energy = 0.0_f32;
    let mut sampled = 0usize;

    for (index, frame) in data.chunks_mut(channels).enumerate() {
        let mic_sample = mic_stage.get(index).copied().unwrap_or(0.0);

        let mut left = 0.0_f32;
        let mut right = 0.0_f32;

        if playing && cursor < total {
            let preview_frame = preview.as_deref().map(|source| (source, preview_ratio));
            let (mixed_left, mixed_right) = mix_frame(
                mix,
                cursor,
                ratio,
                preview_frame,
                gains,
                mic_sample,
                monitor && !latency_test,
            );
            left += mixed_left;
            right += mixed_right;

            cursor += 1;
        }

        if latency_test {
            if !latency_clicked {
                if latency_countdown > 0 {
                    latency_countdown -= 1;
                } else {
                    latency_clicked = true;
                    shared.latency_test_clicked.store(true, Ordering::Relaxed);
                    shared.latency_test_click_mic_total.store(
                        shared.mic_total_frames.load(Ordering::Relaxed),
                        Ordering::Relaxed,
                    );
                    latency_click_remaining = click_length;
                }
            }
            if latency_click_remaining > 0 {
                let index = click_length - latency_click_remaining;
                let click = click_tone(index, sample_rate);
                left += click;
                right += click;
                latency_click_remaining -= 1;
            }
        }

        if let Some(sample) = frame.first_mut() {
            *sample = T::from_sample(left.clamp(-1.0, 1.0));
        }
        if channels > 1
            && let Some(sample) = frame.get_mut(1)
        {
            *sample = T::from_sample(right.clamp(-1.0, 1.0));
        }
        for sample in frame.iter_mut().skip(2) {
            *sample = T::from_sample(0.0);
        }

        energy += left * left + right * right;
        sampled += 2;
    }

    if latency_test {
        shared
            .latency_test_countdown
            .store(latency_countdown, Ordering::Relaxed);
        shared
            .latency_test_click_remaining
            .store(latency_click_remaining, Ordering::Relaxed);
    }

    if let Ok(mut levels) = shared.levels.try_lock() {
        let level = if sampled > 0 {
            (energy / sampled as f32).sqrt().clamp(0.0, 1.0)
        } else {
            0.0
        };
        if levels.len() >= LEVEL_COUNT {
            levels.pop_front();
        }
        levels.push_back(level);
    }

    let preview_ended = preview
        .as_ref()
        .is_some_and(|source| cursor >= source.end_frame.min(total));
    let finished = playing && cursor >= total;
    shared.cursor.store(cursor, Ordering::Relaxed);
    if finished || preview_ended {
        shared.playing.store(false, Ordering::Relaxed);
    }
    if preview_ended {
        shared.previewing.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_mix() -> Mix {
        Mix {
            instrumental: vec![1.0, 2.0, 3.0, 4.0],
            guide: Some(vec![10.0, 20.0, 30.0, 40.0]),
            frames: 2,
            pitch_window: Vec::new(),
        }
    }

    #[test]
    fn interpolate_holds_the_last_frame_at_the_edge() {
        let samples = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(interpolate(&samples, 2, 2, 0, 1.5, Edge::HoldLast), 3.0);
        assert_eq!(interpolate(&samples, 2, 2, 1, 1.5, Edge::HoldLast), 4.0);
    }

    #[test]
    fn interpolate_is_silent_outside_for_pitch_reads() {
        let samples = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(interpolate(&samples, 2, 2, 0, 2.0, Edge::Silence), 0.0);
        assert_eq!(interpolate(&samples, 2, 2, 0, -0.5, Edge::Silence), 0.0);
    }

    #[test]
    fn mix_frame_applies_instrumental_and_guide_gains() {
        let mix = test_mix();
        let gains = FrameGains {
            instrumental: 0.5,
            guide: 0.25,
            ..FrameGains::default()
        };
        assert_eq!(mix_frame(&mix, 0, 1.0, None, gains, 0.0, false), (3.0, 6.0));
        assert_eq!(
            mix_frame(&mix, 1, 1.0, None, gains, 0.0, false),
            (9.0, 12.0)
        );
    }

    #[test]
    fn mix_frame_adds_review_vocal_from_its_start() {
        let mix = test_mix();
        let preview = PreviewSource {
            vocal: Arc::new(vec![100.0, 200.0]),
            start_frame: 1,
            play_start_frame: 1,
            end_frame: 2,
            key_shift: 0,
        };
        let gains = FrameGains {
            review_backing: 1.0,
            review_vocal: 1.0,
            ..FrameGains::default()
        };
        assert_eq!(
            mix_frame(&mix, 0, 1.0, Some((&preview, 1.0)), gains, 0.0, false),
            (1.0, 2.0)
        );
        assert_eq!(
            mix_frame(&mix, 1, 1.0, Some((&preview, 1.0)), gains, 0.0, false),
            (103.0, 104.0)
        );
    }

    fn test_preview() -> PreviewSource {
        PreviewSource {
            vocal: Arc::new(vec![100.0, 200.0]),
            start_frame: 0,
            play_start_frame: 0,
            end_frame: 2,
            key_shift: 0,
        }
    }

    #[test]
    fn zero_instrumental_gain_lets_only_the_guide_through() {
        let mix = test_mix();
        let gains = FrameGains {
            instrumental: 0.0,
            guide: 1.0,
            ..FrameGains::default()
        };
        assert_eq!(
            mix_frame(&mix, 0, 1.0, None, gains, 0.0, false),
            (10.0, 20.0)
        );
    }

    #[test]
    fn zero_guide_gain_lets_only_the_instrumental_through() {
        let mix = test_mix();
        let gains = FrameGains {
            instrumental: 1.0,
            guide: 0.0,
            ..FrameGains::default()
        };
        assert_eq!(mix_frame(&mix, 0, 1.0, None, gains, 0.0, false), (1.0, 2.0));
    }

    #[test]
    fn both_gains_zero_produce_silence() {
        let mix = test_mix();
        let gains = FrameGains::default();
        assert_eq!(mix_frame(&mix, 0, 1.0, None, gains, 0.0, false), (0.0, 0.0));
        assert_eq!(mix_frame(&mix, 1, 1.0, None, gains, 0.0, false), (0.0, 0.0));
    }

    #[test]
    fn zero_preview_backing_gain_still_plays_the_vocal() {
        let mix = test_mix();
        let preview = test_preview();
        let gains = FrameGains {
            review_backing: 0.0,
            review_vocal: 1.0,
            ..FrameGains::default()
        };
        assert_eq!(
            mix_frame(&mix, 0, 1.0, Some((&preview, 1.0)), gains, 0.0, false),
            (100.0, 100.0)
        );
    }

    #[test]
    fn zero_preview_vocal_gain_still_plays_the_backing() {
        let mix = test_mix();
        let preview = test_preview();
        let gains = FrameGains {
            review_backing: 1.0,
            review_vocal: 0.0,
            ..FrameGains::default()
        };
        assert_eq!(
            mix_frame(&mix, 0, 1.0, Some((&preview, 1.0)), gains, 0.0, false),
            (1.0, 2.0)
        );
    }

    #[test]
    fn unity_ratio_is_transparent() {
        let source: Vec<f32> = (0..64)
            .flat_map(|index| [index as f32, -(index as f32)])
            .collect();
        let window = hann_window();
        for cursor in 0..32 {
            let (left, right) = shifted_stereo(&source, cursor, 1.0, &window);
            assert_eq!(left, cursor as f32);
            assert_eq!(right, -(cursor as f32));
        }
    }

    #[test]
    fn octave_up_roughly_doubles_zero_crossings() {
        let rate = 48_000usize;
        let source: Vec<f32> = (0..rate)
            .flat_map(|index| {
                let sample = (std::f32::consts::TAU * 220.0 * index as f32 / rate as f32).sin();
                [sample, sample]
            })
            .collect();
        let window = hann_window();
        let mut crossings = 0usize;
        let mut previous = 0.0_f32;
        for cursor in 0..rate {
            let (left, _) = shifted_stereo(&source, cursor, 2.0, &window);
            if cursor > 0 && (left >= 0.0) != (previous >= 0.0) {
                crossings += 1;
            }
            previous = left;
        }
        // 220 Hz shifted up an octave becomes 440 Hz, roughly 880 sign changes.
        assert!(crossings > 700, "crossings = {crossings}");
        assert!(crossings < 1_050, "crossings = {crossings}");
    }

    #[test]
    fn output_is_silent_when_the_ring_is_locked() {
        let shared = Shared::default();
        shared.playing.store(true, Ordering::Relaxed);
        shared.mic_monitor.store(true, Ordering::Relaxed);
        shared.mic_gain.store(1.0_f32.to_bits(), Ordering::Relaxed);
        shared
            .instrumental_gain
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
        shared
            .guide_gain
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
        shared.total_frames.store(4, Ordering::Relaxed);
        shared.sample_rate.store(48_000, Ordering::Relaxed);

        let mix = Mix {
            instrumental: vec![0.0; 8],
            guide: None,
            frames: 4,
            pitch_window: Vec::new(),
        };
        let mic = Arc::new(Mutex::new(MicBuffer::new()));

        // Hold the microphone lock from another thread, as the input callback
        // would while it appends a block.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = Arc::clone(&mic);
        let holder_thread = std::thread::spawn(move || {
            let _guard = holder.lock().unwrap();
            ready_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        ready_rx.recv().unwrap();

        let mut data = [0.0_f32; 4];
        let mut stage = Vec::new();
        fill_output(&mut data, 1, &shared, &mix, &mic, &mut stage);

        release_tx.send(()).unwrap();
        holder_thread.join().unwrap();

        // A locked ring must not hold one sample as a DC value; the missing
        // frames stay silent until the input callback publishes the block.
        assert_eq!(data, [0.0; 4]);
        assert!(stage.is_empty());
    }
}
