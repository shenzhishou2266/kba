//! CPAL device selection and stream construction: the default output stream,
//! microphone selection, and the input callback that fills the microphone
//! buffer.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

use crate::latency::LATENCY_TEST_PEAK_GATE;
use crate::mixer::{Mix, fill_output, hann_window};
use crate::state::{Shared, lock};
use crate::stem::decode_stereo_at_rate;

/// Samples the output callback may still have to play, at the output rate.
pub(crate) const MIC_RING_CAPACITY: usize = 8192;
/// Rolling microphone history for pitch analysis. The output callback drains
/// the playback queue, but the pitch loop needs a stable recent window.
pub(crate) const MIC_ANALYSIS_CAPACITY: usize = 8192;
/// Silence cushion kept in `pending` while a take is recorded. The output
/// callback drains one batch at the start of a block, so a block-size mismatch
/// would otherwise leave the tail silent and put a periodic buzz into the dry
/// vocal. The cushion is inaudible and absorbed by the latency compensation.
const MIC_CUSHION_SAMPLES: usize = MIC_RING_CAPACITY / 4;

/// Microphone samples shared by the input callback, the output callback and the
/// pitch control loop through one lock.
///
/// The input callback appends a resampled batch; the output callback drains a
/// batch for playback; the pitch loop reads the newest `MIC_ANALYSIS_CAPACITY`
/// samples. Keeping both queues behind the same mutex removes the second lock
/// from the real-time input path.
pub(crate) struct MicBuffer {
    /// Samples waiting for the output callback, already at the output rate.
    pending: VecDeque<f32>,
    /// Recent samples for pitch analysis. Never drained by playback.
    recent: VecDeque<f32>,
}

impl MicBuffer {
    pub(crate) fn new() -> Self {
        Self {
            pending: VecDeque::with_capacity(MIC_RING_CAPACITY),
            recent: VecDeque::with_capacity(MIC_ANALYSIS_CAPACITY),
        }
    }

    /// Drops queued audio, for example when the microphone device changes.
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.recent.clear();
    }

    /// Refills the silence cushion before a take starts, so the output
    /// callback's batch drain never underruns while the input callback catches
    /// up with its own block cadence.
    pub(crate) fn prefill_silence(&mut self) {
        let missing = MIC_CUSHION_SAMPLES.saturating_sub(self.pending.len());
        if missing > 0 {
            self.pending.extend(std::iter::repeat_n(0.0, missing));
        }
    }

    /// Copies the oldest `max` samples into `out` for the output callback. The
    /// caller holds the lock only for this copy and then releases it.
    pub(crate) fn drain_into(&mut self, max: usize, out: &mut Vec<f32>) {
        out.clear();
        let count = self.pending.len().min(max);
        out.extend(self.pending.drain(..count));
    }

    /// Copies the newest `count` samples into `window` for pitch detection.
    pub(crate) fn latest_into(&self, count: usize, window: &mut Vec<f32>) -> bool {
        if count == 0 || self.recent.len() < count {
            return false;
        }
        let skip = self.recent.len() - count;
        window.clear();
        window.reserve(count);
        window.extend(self.recent.iter().skip(skip).copied());
        true
    }
}

/// Downmix and resampling state for the microphone input callback. Only the
/// input stream owns it, so it stays outside the shared mutex and the lock is
/// held just long enough to append the finished batch.
struct MicResampler {
    mono: Vec<f32>,
    resampled: Vec<f32>,
    /// Input samples kept between callbacks: the tail of the previous block
    /// plus the current block. The sinc kernel needs samples on both sides of
    /// each output position, so this removes the block-boundary truncation that
    /// would otherwise add a buzz at the input-callback rate.
    buffer: Vec<f32>,
    /// Per-channel energy for the current block, reused across callbacks.
    energy: Vec<f64>,
    /// Channel currently used for the mono feed; hysteresis avoids switching
    /// between two similar channels on every block.
    channel: usize,
    /// Input samples per output sample: input_rate / output_rate.
    step: f64,
    /// Position of the next output sample inside `buffer`.
    phase: f64,
}

impl MicResampler {
    fn new(input_rate: u32, output_rate: u32) -> Self {
        Self {
            mono: Vec::with_capacity(2048),
            resampled: Vec::with_capacity(2048),
            buffer: Vec::with_capacity(4096),
            energy: Vec::with_capacity(8),
            channel: 0,
            step: if input_rate == 0 || output_rate == 0 {
                1.0
            } else {
                input_rate as f64 / output_rate as f64
            },
            phase: 0.0,
        }
    }

    /// Downmixes `data` to mono, resamples it to the output rate, and returns
    /// both the native mono feed and the output-rate monitoring feed.
    fn process<T>(&mut self, data: &[T], channels: usize) -> (&[f32], &[f32])
    where
        T: Sample,
        f32: FromSample<T>,
    {
        let channels = channels.max(1);
        // A mono microphone exposed as a stereo endpoint often puts the voice
        // on one channel. Averaging would halve the voice and mix in the other
        // channel's noise, so pick the loudest channel for the block instead.
        self.energy.clear();
        self.energy.resize(channels, 0.0);
        for frame in data.chunks(channels) {
            for (channel, sample) in frame.iter().enumerate() {
                let value = f32::from_sample(*sample) as f64;
                self.energy[channel] += value * value;
            }
        }
        let channel = self
            .energy
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| left.total_cmp(right))
            .map(|(index, energy)| {
                // Keep the previous channel unless another is clearly louder;
                // this avoids alternating between two near-equal channels.
                let previous = self.energy.get(self.channel).copied().unwrap_or(0.0);
                if previous * 1.5 >= *energy {
                    self.channel
                } else {
                    index
                }
            })
            .unwrap_or(0);
        self.channel = channel;

        self.mono.clear();
        self.mono.reserve(data.len() / channels);
        for frame in data.chunks(channels) {
            self.mono.push(
                frame
                    .get(channel)
                    .copied()
                    .map(f32::from_sample)
                    .unwrap_or(0.0),
            );
        }

        // Same input/output rate: the resampler is the identity. Copy the mono
        // feed directly instead of running the sinc kernel and holding a tail;
        // this removes the per-block DSP cost and the extra buffering that can
        // otherwise add a click or stress the input callback.
        if (self.step - 1.0).abs() < 1e-9 {
            self.resampled.clear();
            self.resampled.extend_from_slice(&self.mono);
            self.buffer.clear();
            self.phase = 0.0;
            return (&self.resampled, &self.mono);
        }

        self.buffer.extend_from_slice(&self.mono);
        self.resampled.clear();
        let available = self.buffer.len();
        let cutoff = (1.0 / self.step).min(1.0);
        let mut position = self.phase.max(0.0);
        // Only emit positions whose whole kernel (up to +RESAMPLE_TAPS) is
        // available; the tail stays for the next block.
        while position + RESAMPLE_TAPS as f64 <= available as f64 - 1.0 {
            let center = position.floor() as i64;
            let mut sum = 0.0_f64;
            let mut weight_sum = 0.0_f64;
            for tap in -RESAMPLE_TAPS + 1..=RESAMPLE_TAPS {
                let index = center + tap;
                if index < 0 || index >= available as i64 {
                    continue;
                }
                let x = (position - index as f64) * cutoff;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let window =
                    0.5 + 0.5 * (std::f64::consts::PI * tap as f64 / RESAMPLE_TAPS as f64).cos();
                let weight = sinc * window;
                sum += self.buffer[index as usize] as f64 * weight;
                weight_sum += weight;
            }
            self.resampled.push(if weight_sum.abs() > 1e-9 {
                (sum / weight_sum) as f32
            } else {
                0.0
            });
            position += self.step;
        }

        let consumed = (position.floor() as usize).saturating_sub(RESAMPLE_TAPS as usize);
        if consumed > 0 {
            self.buffer.drain(..consumed);
            position -= consumed as f64;
        }
        self.phase = position;
        (&self.resampled, &self.mono)
    }
}

/// Appends a whole batch to a capacity-limited ring, dropping the oldest
/// samples when the batch would overflow it. `VecDeque::drain`/`extend` keep
/// this to bulk moves instead of a per-sample `pop_front`.
fn extend_capped(ring: &mut VecDeque<f32>, samples: &[f32], capacity: usize) {
    if capacity == 0 || samples.is_empty() {
        return;
    }
    if samples.len() >= capacity {
        ring.clear();
        ring.extend(samples[samples.len() - capacity..].iter().copied());
        return;
    }
    let overflow = ring
        .len()
        .saturating_add(samples.len())
        .saturating_sub(capacity);
    if overflow > 0 {
        ring.drain(..overflow);
    }
    ring.extend(samples.iter().copied());
}

/// Half-width of the windowed-sinc kernel used by the microphone resampler.
/// 16 taps total: enough to suppress aliasing when decimating, cheap enough for
/// one input callback block.
const RESAMPLE_TAPS: i64 = 8;

/// Streaming band-limited resampler used by the microphone input path.
///
/// Samples are produced at `position = 0, step, 2 * step, ...` and interpolated
/// with a Hann-windowed sinc. When `step > 1` (decimating) the kernel cutoff is
/// lowered to the output Nyquist, so high-frequency microphone noise is
/// filtered instead of folding back as audible aliasing. `phase` carries the
/// fractional position across chunks.
fn resample_into(input: &[f32], step: f64, phase: &mut f64, output: &mut Vec<f32>) {
    output.clear();
    if input.is_empty() || !step.is_finite() || step <= 0.0 {
        return;
    }

    let len = input.len();
    // Relative cutoff: 1.0 while upsampling, output_rate/input_rate while
    // decimating (anti-aliasing).
    let cutoff = (1.0 / step).min(1.0);
    let mut position = (*phase).max(0.0);
    while position < len as f64 {
        let center = position.floor() as i64;
        let mut sum = 0.0_f64;
        let mut weight_sum = 0.0_f64;
        for tap in -RESAMPLE_TAPS + 1..=RESAMPLE_TAPS {
            let index = center + tap;
            if index < 0 || index >= len as i64 {
                continue;
            }
            let x = (position - index as f64) * cutoff;
            let sinc = if x.abs() < 1e-9 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            };
            let window =
                0.5 + 0.5 * (std::f64::consts::PI * tap as f64 / RESAMPLE_TAPS as f64).cos();
            let weight = sinc * window;
            sum += input[index as usize] as f64 * weight;
            weight_sum += weight;
        }
        output.push(if weight_sum.abs() > 1e-9 {
            (sum / weight_sum) as f32
        } else {
            0.0
        });
        position += step;
    }
    *phase = position - len as f64;
}

/// One-shot band-limited mono resampler used when a native-rate take is
/// prepared for the output-rate mix, off the real-time path.
pub(crate) fn resample_mono_bandlimited(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || input.is_empty() {
        return input.to_vec();
    }
    let step = from_rate as f64 / to_rate as f64;
    let mut phase = 0.0;
    let mut output = Vec::new();
    resample_into(input, step, &mut phase, &mut output);
    output
}

pub(crate) struct Sink {
    pub(crate) _output: cpal::Stream,
    pub(crate) _input: Option<cpal::Stream>,
    pub(crate) _mix: Arc<Mix>,
    /// Shared microphone queue; also read by the pitch control loop.
    pub(crate) mic: Arc<Mutex<MicBuffer>>,
}

/// The default output device and its stream format, resolved on the control
/// thread before a load. The device handle never leaves that thread.
pub(crate) struct OutputTarget {
    device: cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    device_name: String,
}

impl OutputTarget {
    /// Sample rate the stems must be resampled to before `build_sink`.
    pub(crate) fn rate(&self) -> u32 {
        self.config.sample_rate
    }
}

pub(crate) fn output_target() -> Result<OutputTarget, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "没有可用的音频输出设备".to_string())?;
    let device_name = device
        .description()
        .map(|description| description.name().to_string())
        .unwrap_or_else(|_| "默认输出设备".to_string());
    let supported = device
        .default_output_config()
        .map_err(|error| format!("读取输出设备配置失败: {error}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    Ok(OutputTarget {
        device,
        config,
        format,
        device_name,
    })
}

/// Decoded stems already resampled to the output rate. Pure data, so it can be
/// produced on the loading worker.
pub(crate) struct DecodedStems {
    pub(crate) instrumental: Vec<f32>,
    pub(crate) guide: Option<Vec<f32>>,
}

/// Decodes both stems and resamples them to `rate` in one streaming pass. This
/// is the expensive part of a load and runs on the loading worker, never on the
/// control thread.
pub(crate) fn decode_stems(
    instrumental: &Path,
    vocals: Option<&Path>,
    rate: u32,
) -> Result<DecodedStems, String> {
    let instrumental = decode_stereo_at_rate(instrumental, rate)?;
    let guide = match vocals {
        Some(path) => Some(decode_stereo_at_rate(path, rate)?),
        None => None,
    };

    if instrumental.len() / 2 == 0 {
        return Err("音轨没有解码出音频数据".to_string());
    }
    Ok(DecodedStems {
        instrumental,
        guide,
    })
}

/// Builds the CPAL streams for already-decoded stems. Stream creation must stay
/// on the control thread that owns the sink.
pub(crate) fn build_sink(
    shared: &Arc<Shared>,
    target: OutputTarget,
    stems: DecodedStems,
) -> Result<Sink, String> {
    let OutputTarget {
        device,
        config,
        format: sample_format,
        device_name,
    } = target;
    let rate = config.sample_rate;
    let has_guide = stems.guide.is_some();
    let frames = stems.instrumental.len() / 2;

    let mix = Arc::new(Mix {
        instrumental: stems.instrumental,
        guide: stems.guide,
        frames,
        pitch_window: hann_window(),
    });
    let mic = Arc::new(Mutex::new(MicBuffer::new()));

    let output = build_output_stream(
        &device,
        config,
        sample_format,
        Arc::clone(shared),
        Arc::clone(&mix),
        Arc::clone(&mic),
    )?;
    output
        .play()
        .map_err(|error| format!("启动输出流失败: {error}"))?;

    let preferred_mic = lock(&shared.preferred_mic).clone();
    let (input, mic_name) =
        match build_mic_stream(shared, Arc::clone(&mic), rate, preferred_mic.as_deref()) {
            Ok((stream, name)) => {
                *lock(&shared.mic_error) =
                    mic_selection_warning(preferred_mic.as_deref(), name.as_deref());
                (Some(stream), name)
            }
            Err(error) => {
                // Microphone failure must not stop instrumental playback.
                eprintln!("[audio] 麦克风不可用: {error}");
                *lock(&shared.mic_error) = Some(error);
                (None, None)
            }
        };

    shared.sample_rate.store(rate, Ordering::Relaxed);
    shared.total_frames.store(frames, Ordering::Relaxed);
    shared.cursor.store(0, Ordering::Relaxed);
    shared.playing.store(false, Ordering::Relaxed);
    shared
        .pitch_reference_is_guide
        .store(has_guide, Ordering::Relaxed);
    shared
        .mic_available
        .store(input.is_some(), Ordering::Relaxed);
    *lock(&shared.output_device) = device_name;
    *lock(&shared.mic_device) = mic_name;

    Ok(Sink {
        _output: output,
        _input: input,
        _mix: mix,
        mic,
    })
}

pub(crate) fn build_output_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    shared: Arc<Shared>,
    mix: Arc<Mix>,
    mic: Arc<Mutex<MicBuffer>>,
) -> Result<cpal::Stream, String> {
    match format {
        SampleFormat::F32 => build_output_typed::<f32>(device, config, shared, mix, mic),
        SampleFormat::I16 => build_output_typed::<i16>(device, config, shared, mix, mic),
        SampleFormat::U16 => build_output_typed::<u16>(device, config, shared, mix, mic),
        SampleFormat::I32 => build_output_typed::<i32>(device, config, shared, mix, mic),
        SampleFormat::U32 => build_output_typed::<u32>(device, config, shared, mix, mic),
        SampleFormat::I8 => build_output_typed::<i8>(device, config, shared, mix, mic),
        SampleFormat::U8 => build_output_typed::<u8>(device, config, shared, mix, mic),
        SampleFormat::F64 => build_output_typed::<f64>(device, config, shared, mix, mic),
        other => Err(format!("不支持的输出采样格式: {other}")),
    }
}

fn build_output_typed<T>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: Arc<Shared>,
    mix: Arc<Mix>,
    mic: Arc<Mutex<MicBuffer>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    // Preallocated staging buffer: the callback drains one batch per block and
    // never allocates while the ring has a normal backlog.
    let mut mic_stage: Vec<f32> = Vec::with_capacity(MIC_RING_CAPACITY);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                fill_output(data, channels, &shared, &mix, &mic, &mut mic_stage);
            },
            |error| {
                if error.kind() != cpal::ErrorKind::Xrun {
                    eprintln!("[audio] 输出流错误: {error}");
                }
            },
            None,
        )
        .map_err(|error| format!("创建输出流失败: {error}"))
}

pub(crate) fn mic_selection_warning(
    requested: Option<&str>,
    actual: Option<&str>,
) -> Option<String> {
    let requested = requested?;
    let actual = actual?;
    (requested != actual).then(|| format!("找不到麦克风“{requested}”，已改用“{actual}”"))
}

pub(crate) fn build_mic_stream(
    shared: &Arc<Shared>,
    mic: Arc<Mutex<MicBuffer>>,
    target_rate: u32,
    preferred: Option<&str>,
) -> Result<(cpal::Stream, Option<String>), String> {
    let host = cpal::default_host();
    let selected = preferred.and_then(|wanted| {
        host.input_devices().ok().and_then(|devices| {
            devices.into_iter().find(|device| {
                device
                    .description()
                    .is_ok_and(|description| description.name() == wanted)
            })
        })
    });
    let device = selected
        .or_else(|| host.default_input_device())
        .ok_or_else(|| "没有可用的麦克风".to_string())?;
    let name = device
        .description()
        .map(|description| description.name().to_string())
        .ok();
    let supported = device
        .default_input_config()
        .map_err(|error| format!("读取麦克风配置失败: {error}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let input_rate = config.sample_rate;
    eprintln!(
        "[audio] microphone {} ({} Hz -> output {} Hz)",
        name.as_deref().unwrap_or("default"),
        input_rate,
        target_rate
    );

    let stream = match format {
        SampleFormat::F32 => {
            build_input_typed::<f32>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::I16 => {
            build_input_typed::<i16>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::U16 => {
            build_input_typed::<u16>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::I32 => {
            build_input_typed::<i32>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::U32 => {
            build_input_typed::<u32>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::I8 => {
            build_input_typed::<i8>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::U8 => {
            build_input_typed::<u8>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        SampleFormat::F64 => {
            build_input_typed::<f64>(&device, config, target_rate, mic, Arc::clone(shared))
        }
        other => return Err(format!("不支持的输入采样格式: {other}")),
    }?;

    shared.mic_sample_rate.store(input_rate, Ordering::Relaxed);
    stream
        .play()
        .map_err(|error| format!("启动麦克风流失败: {error}"))?;
    shared.mic_available.store(true, Ordering::Relaxed);
    Ok((stream, name))
}

fn build_input_typed<T>(
    device: &cpal::Device,
    config: StreamConfig,
    target_rate: u32,
    mic: Arc<Mutex<MicBuffer>>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let input_rate = config.sample_rate;
    let mut resampler = MicResampler::new(input_rate, target_rate);
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                fill_input(data, channels, &mut resampler, &mic, &shared);
            },
            |error| {
                if error.kind() != cpal::ErrorKind::Xrun {
                    eprintln!("[audio] 麦克风流错误: {error}");
                }
            },
            None,
        )
        .map_err(|error| format!("创建麦克风流失败: {error}"))
}

fn fill_input<T>(
    data: &[T],
    channels: usize,
    resampler: &mut MicResampler,
    mic: &Mutex<MicBuffer>,
    shared: &Shared,
) where
    T: Sample,
    f32: FromSample<T>,
{
    // `resampled` is the output-rate monitoring feed; `mono` is the native
    // capture used by recording, pitch and the latency measurement. Recording
    // stays at the device rate, like Nightingale, so no resampler sits in the
    // recording path.
    let (resampled, mono) = resampler.process(data, channels);

    let mut total = shared.mic_total_frames.load(Ordering::Relaxed);
    let test_active = shared.latency_test_running.load(Ordering::Relaxed);
    let clicked = shared.latency_test_clicked.load(Ordering::Relaxed);
    let click_total = shared.latency_test_click_mic_total.load(Ordering::Relaxed);
    let mic_rate = shared.mic_sample_rate.load(Ordering::Relaxed) as usize;
    let min_delay = (mic_rate / 200).max(1);
    let mut peak_amp = f32::from_bits(shared.latency_test_peak_amp.load(Ordering::Relaxed));
    let mut peak_total = shared.latency_test_peak_mic_total.load(Ordering::Relaxed);

    for &sample in mono {
        total = total.saturating_add(1);
        if test_active && clicked && total > click_total.saturating_add(min_delay) {
            let amplitude = sample.abs();
            if amplitude > peak_amp && amplitude >= LATENCY_TEST_PEAK_GATE {
                peak_amp = amplitude;
                peak_total = total;
            }
        }
    }

    // One lock for both queues: the monitoring feed is at the output rate, the
    // pitch history at the native capture rate.
    {
        let mut mic = lock(mic);
        let MicBuffer { pending, recent } = &mut *mic;
        extend_capped(pending, resampled, MIC_RING_CAPACITY);
        extend_capped(recent, mono, MIC_ANALYSIS_CAPACITY);
    }

    // Feed the dry-vocal recording straight from the input callback, like
    // Nightingale's capture path. Driving it from the output callback's ring
    // adds gaps whenever the two stream clocks drift, which is audible as a
    // crackle and was the main difference from Nightingale.
    if shared.recording.load(Ordering::Relaxed) {
        let gate = shared.record_gate_frame.load(Ordering::Relaxed);
        let cursor = shared.cursor.load(Ordering::Relaxed);
        let total = shared.total_frames.load(Ordering::Relaxed);
        if cursor >= gate
            && (total == 0 || cursor < total)
            && let Ok(mut buffer) = shared.record_buffer.try_lock()
        {
            buffer.extend_from_slice(mono);
            shared
                .record_frames
                .fetch_add(mono.len(), Ordering::Relaxed);
        }
    }

    shared.mic_total_frames.store(total, Ordering::Relaxed);
    if test_active {
        shared
            .latency_test_peak_amp
            .store(peak_amp.to_bits(), Ordering::Relaxed);
        shared
            .latency_test_peak_mic_total
            .store(peak_total, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_selection_warning_only_when_fallback_was_used() {
        assert!(mic_selection_warning(None, Some("default")).is_none());
        assert!(mic_selection_warning(Some("usb"), Some("usb")).is_none());
        assert!(mic_selection_warning(Some("usb"), Some("default")).is_some());
    }

    #[test]
    fn batch_push_and_drain_preserves_order() {
        let mic = Mutex::new(MicBuffer::new());
        {
            let mut buffer = mic.lock().unwrap();
            buffer.pending.extend([0.1, 0.2, 0.3]);
            buffer.recent.extend([0.1, 0.2, 0.3]);
            buffer.pending.extend([0.4, 0.5]);
            buffer.recent.extend([0.4, 0.5]);
        }

        let mut buffer = mic.lock().unwrap();
        let mut out = Vec::new();
        buffer.drain_into(3, &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
        buffer.drain_into(8, &mut out);
        assert_eq!(out, vec![0.4, 0.5]);
        assert!(buffer.pending.is_empty());
    }

    #[test]
    fn pitch_window_survives_playback_drain() {
        let mic = Mutex::new(MicBuffer::new());
        {
            let mut buffer = mic.lock().unwrap();
            buffer.pending.extend([1.0, 2.0, 3.0, 4.0]);
            buffer.recent.extend([1.0, 2.0, 3.0, 4.0]);
        }

        let mut buffer = mic.lock().unwrap();
        let mut out = Vec::new();
        buffer.drain_into(2, &mut out);
        assert_eq!(out, vec![1.0, 2.0]);

        let mut window = Vec::new();
        assert!(buffer.latest_into(3, &mut window));
        assert_eq!(window, vec![2.0, 3.0, 4.0]);
    }

    #[test]
    fn input_resampler_keeps_the_ring_at_the_output_rate() {
        let shared = Shared::default();
        shared.mic_sample_rate.store(48_000, Ordering::Relaxed);
        let mic = Mutex::new(MicBuffer::new());
        let mut resampler = MicResampler::new(44_100, 48_000);
        let input = sine(440.0, 44_100, 4_410);
        for part in input.chunks(441) {
            fill_input(part, 1, &mut resampler, &mic, &shared);
        }

        let buffer = mic.lock().unwrap();
        // The streaming kernel keeps a short input tail for the next block, so
        // the ring ends a few samples short of the exact rate count.
        assert!(
            (buffer.pending.len() as isize - 4_800).abs() <= 16,
            "pending = {}",
            buffer.pending.len()
        );
        // Pitch history is native-rate (44.1 kHz), not the output rate.
        assert!(
            (buffer.recent.len() as isize - 4_410).abs() <= 16,
            "recent = {}",
            buffer.recent.len()
        );
    }

    #[test]
    fn same_rate_resampler_is_a_transparent_copy() {
        let mut resampler = MicResampler::new(48_000, 48_000);
        let (out, _) = resampler.process(&[0.1_f32, 0.2, 0.3], 1);
        assert_eq!(out.to_vec(), vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn stereo_downmix_uses_the_loudest_channel() {
        let mut resampler = MicResampler::new(48_000, 48_000);
        let mut data = Vec::with_capacity(64 * 2);
        for _ in 0..64 {
            data.push(0.5_f32); // channel 0: the voice
            data.push(0.01_f32); // channel 1: noise on the other input
        }
        let (out, _) = resampler.process(&data, 2);
        let out = out.to_vec();
        assert!(!out.is_empty());
        assert!(
            out.iter().all(|sample| (*sample - 0.5).abs() < 0.01),
            "downmix should take the voice channel, got {:?}",
            &out[..out.len().min(8)]
        );
    }

    #[test]
    fn input_callback_fills_the_record_buffer_when_recording() {
        let shared = Shared::default();
        shared.mic_sample_rate.store(48_000, Ordering::Relaxed);
        shared.recording.store(true, Ordering::Relaxed);
        shared.record_gate_frame.store(0, Ordering::Relaxed);
        shared.cursor.store(0, Ordering::Relaxed);
        let mic = Mutex::new(MicBuffer::new());
        let mut resampler = MicResampler::new(48_000, 48_000);

        fill_input(&[0.1_f32, 0.2, 0.3, 0.4], 1, &mut resampler, &mic, &shared);

        let buffer = shared.record_buffer.lock().unwrap();
        assert_eq!(&buffer[..], &[0.1, 0.2, 0.3, 0.4]);
        assert_eq!(shared.record_frames.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn input_callback_respects_the_record_gate() {
        let shared = Shared::default();
        shared.mic_sample_rate.store(48_000, Ordering::Relaxed);
        shared.recording.store(true, Ordering::Relaxed);
        shared.record_gate_frame.store(100, Ordering::Relaxed);
        shared.cursor.store(0, Ordering::Relaxed);
        let mic = Mutex::new(MicBuffer::new());
        let mut resampler = MicResampler::new(48_000, 48_000);

        fill_input(&[0.1_f32, 0.2], 1, &mut resampler, &mic, &shared);

        assert!(shared.record_buffer.lock().unwrap().is_empty());
        assert_eq!(shared.record_frames.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn capacity_limit_keeps_the_newest_samples() {
        let mut buffer = MicBuffer::new();
        let batch: Vec<f32> = (0..MIC_RING_CAPACITY + 16)
            .map(|index| index as f32)
            .collect();
        {
            let MicBuffer { pending, recent } = &mut buffer;
            extend_capped(pending, &batch, MIC_RING_CAPACITY);
            extend_capped(recent, &batch, MIC_ANALYSIS_CAPACITY);
        }

        assert_eq!(buffer.pending.len(), MIC_RING_CAPACITY);
        assert_eq!(buffer.pending.front().copied(), Some(16.0));
        assert_eq!(
            buffer.pending.back().copied(),
            Some((MIC_RING_CAPACITY + 15) as f32)
        );
        assert_eq!(buffer.recent.len(), MIC_ANALYSIS_CAPACITY);
        assert_eq!(buffer.recent.front().copied(), Some(16.0));
    }

    #[test]
    fn capacity_limit_drops_only_the_oldest_when_the_ring_is_partly_full() {
        let mut ring = VecDeque::from(vec![1.0_f32, 2.0]);
        extend_capped(&mut ring, &[3.0, 4.0, 5.0], 4);
        assert_eq!(ring, VecDeque::from(vec![2.0, 3.0, 4.0, 5.0]));
    }

    fn sine(frequency: f32, sample_rate: u32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                (std::f32::consts::TAU * frequency * index as f32 / sample_rate as f32).sin() * 0.4
            })
            .collect()
    }

    fn resample_chunked(input: &[f32], from_rate: u32, to_rate: u32, chunk: usize) -> Vec<f32> {
        let step = from_rate as f64 / to_rate as f64;
        let mut phase = 0.0;
        let mut all = Vec::new();
        let mut part_out = Vec::new();
        for part in input.chunks(chunk) {
            resample_into(part, step, &mut phase, &mut part_out);
            all.extend_from_slice(&part_out);
        }
        all
    }

    fn zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|pair| (pair[0] >= 0.0) != (pair[1] >= 0.0))
            .count()
    }

    #[test]
    fn resamples_44k1_to_48k_at_the_output_rate() {
        let input = sine(440.0, 44_100, 44_100);
        let output = resample_chunked(&input, 44_100, 48_000, 1_024);
        assert!(
            (output.len() as isize - 48_000).abs() <= 2,
            "len = {}",
            output.len()
        );
        let crossings = zero_crossings(&output);
        assert!(
            (crossings as isize - 880).abs() <= 24,
            "crossings = {crossings}"
        );
    }

    #[test]
    fn resamples_96k_to_48k_at_the_output_rate() {
        let input = sine(440.0, 96_000, 96_000);
        let output = resample_chunked(&input, 96_000, 48_000, 1_024);
        assert!(
            (output.len() as isize - 48_000).abs() <= 2,
            "len = {}",
            output.len()
        );
        let crossings = zero_crossings(&output);
        assert!(
            (crossings as isize - 880).abs() <= 24,
            "crossings = {crossings}"
        );
    }

    #[test]
    fn resample_phase_carries_across_chunks() {
        let input = sine(220.0, 44_100, 8_000);
        let one_shot = resample_chunked(&input, 44_100, 48_000, input.len());
        let chunked = resample_chunked(&input, 44_100, 48_000, 333);
        assert!(
            (one_shot.len() as isize - chunked.len() as isize).abs() <= 1,
            "one-shot = {}, chunked = {}",
            one_shot.len(),
            chunked.len()
        );
    }

    #[test]
    fn resample_truncates_the_kernel_at_the_end() {
        let mut phase = 0.0;
        let mut output = Vec::new();
        resample_into(&[1.0, 2.0], 1.5, &mut phase, &mut output);
        // Two output positions (0 and 1.5); the kernel is truncated at the
        // buffer edges, so only the phase contract is fixed here.
        assert_eq!(output.len(), 2);
        assert!((phase - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn downsample_suppresses_content_above_the_output_nyquist() {
        // A 30 kHz tone sampled at 96 kHz is above the 24 kHz output Nyquist.
        // A linear decimator folds it back to 18 kHz; the band-limited kernel
        // must attenuate it instead.
        let input = sine(30_000.0, 96_000, 96_000);
        let output = resample_chunked(&input, 96_000, 48_000, 1_024);
        let rms = (output.iter().map(|sample| sample * sample).sum::<f32>()
            / output.len().max(1) as f32)
            .sqrt();
        assert!(rms < 0.05, "aliased RMS = {rms}");
    }
}
