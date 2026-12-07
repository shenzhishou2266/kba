//! Stem decoding and sample-rate conversion.
//!
//! Symphonia turns a file into interleaved stereo f32 frames. Stems are
//! resampled to the output device's rate as each packet is decoded, so the
//! finished output is the only whole-stem buffer that stays alive. The batch
//! resamplers are kept as test oracles. Linear interpolation is intentional for
//! this first pass; a band-limited resampler can replace it later without
//! changing the public API.

use std::io::ErrorKind;
use std::path::Path;

use crate::mixer::{Edge, interpolate};
use symphonia::core::audio::{AudioBufferRef, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Upper bound for the upfront allocation derived from `n_frames`. A malformed
/// container header must not make us reserve an unbounded amount of memory
/// before any audio is decoded; a longer stream simply grows normally.
const MAX_PREALLOCATED_SAMPLES: usize = 64 * 1024 * 1024;

/// Samples to reserve for the interleaved output at the target rate. When the
/// container reports a source frame count, scale it by `to_rate / from_rate`
/// (capped); otherwise start with one second of output and let the buffer grow
/// from there.
fn initial_sample_capacity(
    n_frames: Option<u64>,
    from_rate: u32,
    to_rate: u32,
    channels: usize,
) -> usize {
    let channels = channels.max(1);
    let samples = match n_frames {
        Some(frames) => {
            let output_frames = frames.saturating_mul(to_rate as u64) / from_rate.max(1) as u64;
            usize::try_from(output_frames)
                .ok()
                .and_then(|frames| frames.checked_mul(channels))
                .unwrap_or(usize::MAX)
        }
        None => (to_rate as usize).saturating_mul(channels),
    };
    samples.min(MAX_PREALLOCATED_SAMPLES)
}

/// Linear resampler fed one source frame at a time while packets are decoded.
///
/// Only the previous source frame is retained in `carry`; the position of the
/// next output frame is recomputed from `out_index` instead of accumulating
/// `position += ratio`, so the arithmetic stays bit-identical to the batch
/// resamplers. `output` is the only whole-stem buffer.
struct StreamingLinearResampler {
    from_rate: u32,
    to_rate: u32,
    ratio: f64,
    /// Interleaved channels of both the source frames and the output.
    stride: usize,
    /// Source frames consumed so far.
    frames_seen: u64,
    /// Global index of the next output frame to emit.
    out_index: u64,
    /// Last source frame, kept for interpolation across packet boundaries.
    carry: [f32; 2],
    output: Vec<f32>,
}

impl StreamingLinearResampler {
    fn new(from_rate: u32, to_rate: u32, stride: usize, capacity: usize) -> Self {
        debug_assert!(stride == 1 || stride == 2);
        Self {
            from_rate,
            to_rate,
            ratio: from_rate.max(1) as f64 / to_rate.max(1) as f64,
            stride,
            frames_seen: 0,
            out_index: 0,
            carry: [0.0; 2],
            output: Vec::with_capacity(capacity),
        }
    }

    fn is_identity(&self) -> bool {
        self.from_rate == self.to_rate
    }

    /// Appends one source frame, emitting any output position whose two source
    /// frames are now available. Positions are produced in order; at this point
    /// the pending position lies in `[frames_seen - 1, frames_seen)`, so its
    /// `current` source frame is the carry and its `next` is `frame`.
    fn push_frame(&mut self, frame: &[f32]) {
        debug_assert_eq!(frame.len(), self.stride);
        if self.is_identity() {
            self.output.extend_from_slice(frame);
            self.frames_seen += 1;
            return;
        }
        if self.frames_seen > 0 {
            loop {
                let position = self.out_index as f64 * self.ratio;
                if position >= self.frames_seen as f64 {
                    break;
                }
                let source = position.floor() as u64;
                let fraction = (position - source as f64) as f32;
                for channel in 0..self.stride {
                    let current = self.carry[channel];
                    let next = frame[channel];
                    self.output.push(current + (next - current) * fraction);
                }
                self.out_index += 1;
            }
        }
        self.carry[..self.stride].copy_from_slice(frame);
        self.frames_seen += 1;
    }

    /// Emits the hold-last tail and returns the finished output. Every position
    /// left after the source ends has `floor(position) >= frames_seen - 1`, so
    /// it repeats the final frame, matching `Edge::HoldLast`.
    fn finish(mut self) -> Vec<f32> {
        if self.frames_seen == 0 || self.is_identity() {
            return self.output;
        }
        let output_frames = (self.frames_seen.saturating_mul(self.to_rate as u64)
            / self.from_rate.max(1) as u64)
            .max(1) as usize;
        while (self.out_index as usize) < output_frames {
            self.output.extend_from_slice(&self.carry[..self.stride]);
            self.out_index += 1;
        }
        self.output
    }

    /// Source frames retained between pushes: at most the carry frame, never a
    /// growing backlog of decoded packets.
    #[cfg(test)]
    fn held_source_frames(&self) -> usize {
        usize::from(self.frames_seen != 0)
    }
}

/// How a stereo decode is folded before the streaming resampler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Downmix {
    Stereo,
    Mono,
}

impl Downmix {
    fn channels(self) -> usize {
        match self {
            Self::Stereo => 2,
            Self::Mono => 1,
        }
    }
}

/// Batch decode result kept for the test oracles.
#[allow(dead_code)]
#[derive(Debug)]
pub(crate) struct DecodedStem {
    pub(crate) samples: Vec<f32>,
    pub(crate) sample_rate: u32,
}

/// Decodes `path` and downmixes to mono after every packet, then resamples the
/// mono stream to `target_rate`. The signature is fixed by the engine boundary.
pub(crate) fn decode_mono(path: &Path, target_rate: u32) -> Result<Vec<f32>, String> {
    decode_streamed(path, target_rate, Downmix::Mono)
}

/// Decodes `path` and resamples it to `target_rate` while packets stream in.
pub(crate) fn decode_stereo_at_rate(path: &Path, target_rate: u32) -> Result<Vec<f32>, String> {
    decode_streamed(path, target_rate, Downmix::Stereo)
}

fn decode_streamed(path: &Path, target_rate: u32, downmix: Downmix) -> Result<Vec<f32>, String> {
    let OpenedTrack {
        mut format,
        track_id,
        sample_rate,
        n_frames,
        mut decoder,
    } = open_track(path)?;

    let channels = downmix.channels();
    let mut resampler = StreamingLinearResampler::new(
        sample_rate,
        target_rate,
        channels,
        initial_sample_capacity(n_frames, sample_rate, target_rate, channels),
    );
    let mut packet_buffer = None;
    // One packet's stereo frames, reused across packets. Only `resampler.output`
    // grows to the whole stem.
    let mut packet_frames = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(error) => return Err(format!("读取音频包失败: {error}")),
        };
        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                packet_frames.clear();
                append_stereo(decoded, &mut packet_frames, &mut packet_buffer);
                match downmix {
                    Downmix::Stereo => {
                        for frame in packet_frames.chunks_exact(2) {
                            resampler.push_frame(frame);
                        }
                    }
                    Downmix::Mono => {
                        for frame in packet_frames.chunks_exact(2) {
                            resampler.push_frame(&[(frame[0] + frame[1]) * 0.5]);
                        }
                    }
                }
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(format!("解码失败: {error}")),
        }
    }

    let samples = resampler.finish();
    if samples.is_empty() {
        return Err(format!("{} 没有解码出音频数据", path.display()));
    }
    Ok(samples)
}

/// One probed track plus its decoder. Both the streaming path and the batch
/// oracle parse the container the same way.
struct OpenedTrack {
    format: Box<dyn FormatReader>,
    track_id: u32,
    sample_rate: u32,
    n_frames: Option<u64>,
    decoder: Box<dyn Decoder>,
}

fn open_track(path: &Path) -> Result<OpenedTrack, String> {
    let file = std::fs::File::open(path)
        .map_err(|error| format!("打开 {} 失败: {error}", path.display()))?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|error| format!("无法识别 {} 的音频格式: {error}", path.display()))?;
    let format = probed.format;

    let (track_id, sample_rate, n_frames, decoder) = {
        let track = format
            .default_track()
            .ok_or_else(|| format!("{} 没有音频轨道", path.display()))?;
        let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|error| format!("不支持的编码: {error}"))?;
        (track.id, sample_rate, track.codec_params.n_frames, decoder)
    };

    Ok(OpenedTrack {
        format,
        track_id,
        sample_rate,
        n_frames,
        decoder,
    })
}

/// Batch mono resampler kept as a test oracle.
#[allow(dead_code)]
pub(crate) fn resample_mono(input: Vec<f32>, from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || input.is_empty() {
        return input;
    }
    let output_frames =
        ((input.len() as u64 * to_rate as u64 / from_rate.max(1) as u64) as usize).max(1);
    let ratio = from_rate as f64 / to_rate as f64;
    let last_frame = input.len() - 1;
    let mut output = Vec::with_capacity(output_frames);

    // Interior frames use the same arithmetic as `interpolate` with
    // `Edge::HoldLast`, inlined so position/floor/fraction happen once per
    // frame. The final frame still goes through `interpolate` to keep the edge
    // rule in one place.
    for frame in 0..output_frames {
        let position = frame as f64 * ratio;
        let source = position.floor() as usize;
        if source >= last_frame {
            output.push(interpolate(
                &input,
                input.len(),
                1,
                0,
                position,
                Edge::HoldLast,
            ));
            continue;
        }
        let fraction = (position - source as f64) as f32;
        let current = input[source];
        let next = input[source + 1];
        output.push(current + (next - current) * fraction);
    }

    output
}

/// Whole-file batch decoder kept as a test oracle for `decode_stereo_at_rate`.
#[allow(dead_code)]
pub(crate) fn decode_stereo(path: &Path) -> Result<DecodedStem, String> {
    let OpenedTrack {
        mut format,
        track_id,
        sample_rate,
        n_frames,
        mut decoder,
    } = open_track(path)?;

    let mut samples = Vec::with_capacity(initial_sample_capacity(
        n_frames,
        sample_rate,
        sample_rate,
        2,
    ));
    let mut packet_buffer = None;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(error) => return Err(format!("读取音频包失败: {error}")),
        };
        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => append_stereo(decoded, &mut samples, &mut packet_buffer),
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(format!("解码失败: {error}")),
        }
    }

    if samples.is_empty() {
        return Err(format!("{} 没有解码出音频数据", path.display()));
    }

    Ok(DecodedStem {
        samples,
        sample_rate,
    })
}

/// Appends one decoded packet as interleaved stereo, reusing `buffer` across
/// packets of the same track. A new allocation is only made when a packet
/// needs more capacity than the current buffer (normally just the first
/// packet).
pub(crate) fn append_stereo(
    decoded: AudioBufferRef<'_>,
    output: &mut Vec<f32>,
    buffer: &mut Option<SampleBuffer<f32>>,
) {
    let spec: SignalSpec = *decoded.spec();
    let channels = spec.channels.count();
    if channels == 0 {
        return;
    }

    let required = decoded.capacity().saturating_mul(channels);
    if buffer
        .as_ref()
        .is_none_or(|buffer| buffer.capacity() < required)
    {
        *buffer = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
    }
    let Some(buffer) = buffer.as_mut() else {
        return;
    };

    buffer.clear();
    buffer.copy_interleaved_ref(decoded);
    append_interleaved(buffer.samples(), channels, output);
}

/// Appends one decoded packet as interleaved stereo. Mono is duplicated to
/// both channels; multichannel keeps only the first two channels.
fn append_interleaved(samples: &[f32], channels: usize, output: &mut Vec<f32>) {
    match channels {
        1 => {
            output.reserve(samples.len().saturating_mul(2));
            for sample in samples {
                output.push(*sample);
                output.push(*sample);
            }
        }
        2 => output.extend_from_slice(samples),
        _ => {
            output.reserve((samples.len() / channels).saturating_mul(2));
            for frame in samples.chunks_exact(channels) {
                output.extend_from_slice(&frame[..2]);
            }
        }
    }
}

/// Batch stereo resampler kept as a test oracle.
#[allow(dead_code)]
pub(crate) fn resample_stereo(input: Vec<f32>, from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || input.is_empty() {
        return input;
    }

    let source_frames = input.len() / 2;
    if source_frames == 0 {
        return input;
    }

    let output_frames =
        ((source_frames as u64 * to_rate as u64 / from_rate.max(1) as u64) as usize).max(1);
    let ratio = from_rate as f64 / to_rate as f64;
    let last_frame = source_frames - 1;
    let mut output = Vec::with_capacity(output_frames * 2);

    // Interior frames inline `Edge::HoldLast` for both channels, hoisting the
    // position, floor and fraction once per output frame. The arithmetic
    // matches `interpolate` exactly, so small integer ratios keep their exact
    // results; the final frame defers to `interpolate` for the edge rule.
    for frame in 0..output_frames {
        let position = frame as f64 * ratio;
        let source = position.floor() as usize;
        if source >= last_frame {
            output.push(interpolate(
                &input,
                source_frames,
                2,
                0,
                position,
                Edge::HoldLast,
            ));
            output.push(interpolate(
                &input,
                source_frames,
                2,
                1,
                position,
                Edge::HoldLast,
            ));
            continue;
        }
        let fraction = (position - source as f64) as f32;
        let first = source * 2;
        let second = first + 2;

        let current_left = input[first];
        let next_left = input[second];
        output.push(current_left + (next_left - current_left) * fraction);

        let current_right = input[first + 1];
        let next_right = input[second + 1];
        output.push(current_right + (next_right - current_right) * fraction);
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_mono_is_identity_at_the_same_rate() {
        let input = vec![0.0, 1.0, -1.0];
        assert_eq!(resample_mono(input.clone(), 48_000, 48_000), input);
        assert!(resample_mono(Vec::new(), 44_100, 48_000).is_empty());
    }

    #[test]
    fn resample_mono_upsamples_with_linear_interpolation() {
        assert_eq!(
            resample_mono(vec![0.0, 1.0], 2, 4),
            vec![0.0, 0.5, 1.0, 1.0]
        );
    }

    #[test]
    fn resample_mono_downsamples_on_even_positions() {
        assert_eq!(
            resample_mono(vec![0.0, 1.0, 2.0, 3.0], 4, 2),
            vec![0.0, 2.0]
        );
    }

    #[test]
    fn resample_stereo_keeps_channels_interleaved() {
        let input = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let output = resample_stereo(input, 4, 8);
        assert_eq!(
            output,
            vec![
                1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0, 6.0, 6.0, 7.0, 7.0, 8.0, 7.0, 8.0,
            ]
        );
    }

    #[test]
    fn resample_stereo_is_identity_at_the_same_rate() {
        let input = vec![1.0, 2.0, 3.0, 4.0];
        assert_eq!(resample_stereo(input.clone(), 48_000, 48_000), input);
        assert!(resample_stereo(Vec::new(), 44_100, 48_000).is_empty());
    }

    #[test]
    fn initial_capacity_uses_n_frames_or_the_one_second_fallback() {
        assert_eq!(
            initial_sample_capacity(Some(1_000), 44_100, 48_000, 2),
            2_176
        );
        assert_eq!(
            initial_sample_capacity(Some(1_000), 48_000, 48_000, 2),
            2_000
        );
        assert_eq!(initial_sample_capacity(None, 44_100, 48_000, 2), 96_000);
        assert_eq!(initial_sample_capacity(None, 48_000, 48_000, 1), 48_000);
        assert_eq!(initial_sample_capacity(Some(0), 48_000, 48_000, 2), 0);
        assert_eq!(
            initial_sample_capacity(Some(u64::MAX), 48_000, 48_000, 2),
            MAX_PREALLOCATED_SAMPLES
        );
    }

    #[test]
    fn append_interleaved_batches_mono_and_multichannel_packets() {
        let mut output = Vec::new();
        append_interleaved(&[0.5, -0.5], 1, &mut output);
        assert_eq!(output, vec![0.5, 0.5, -0.5, -0.5]);

        output.clear();
        append_interleaved(&[1.0, 2.0, 99.0, 3.0, 4.0, 98.0], 3, &mut output);
        assert_eq!(output, vec![1.0, 2.0, 3.0, 4.0]);

        output.clear();
        append_interleaved(&[7.0, 8.0], 2, &mut output);
        assert_eq!(output, vec![7.0, 8.0]);
    }

    fn write_test_wav(path: &Path, sample_rate: u32, frames: &[(i16, i16)]) {
        use std::io::Write;

        const CHANNELS: u16 = 2;
        const BITS_PER_SAMPLE: u16 = 16;
        let block_align = CHANNELS * BITS_PER_SAMPLE / 8;
        let data_len = frames.len() as u32 * block_align as u32;
        let mut file = std::fs::File::create(path).expect("create test wav");

        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&CHANNELS.to_le_bytes()).unwrap();
        file.write_all(&sample_rate.to_le_bytes()).unwrap();
        file.write_all(&(sample_rate * block_align as u32).to_le_bytes())
            .unwrap();
        file.write_all(&block_align.to_le_bytes()).unwrap();
        file.write_all(&BITS_PER_SAMPLE.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&data_len.to_le_bytes()).unwrap();
        for (left, right) in frames {
            file.write_all(&left.to_le_bytes()).unwrap();
            file.write_all(&right.to_le_bytes()).unwrap();
        }
    }

    fn test_stereo_input(frames: usize) -> Vec<f32> {
        (0..frames * 2)
            .map(|index| ((index as f32) * 0.017).sin() * 0.9)
            .collect()
    }

    fn test_wav_frames(frames: usize) -> Vec<(i16, i16)> {
        (0..frames)
            .map(|index| {
                let left = ((index * 37) % 4_000) as i32 - 2_000;
                let right = ((index * 53) % 4_000) as i32 - 2_000;
                (left as i16, right as i16)
            })
            .collect()
    }

    fn streaming_stereo(
        input: &[f32],
        from_rate: u32,
        to_rate: u32,
        chunk_frames: usize,
    ) -> Vec<f32> {
        let mut resampler = StreamingLinearResampler::new(from_rate, to_rate, 2, 0);
        let chunk_samples = chunk_frames.max(1) * 2;
        for part in input.chunks(chunk_samples) {
            for frame in part.chunks_exact(2) {
                resampler.push_frame(frame);
            }
        }
        resampler.finish()
    }

    fn temp_wav(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "kba-audio-{tag}-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn streaming_resampler_matches_batch_for_common_ratios() {
        let rates = [
            (8_000, 48_000),
            (44_100, 48_000),
            (48_000, 44_100),
            (96_000, 48_000),
            (48_000, 48_000),
            (32_000, 44_100),
        ];
        let frames = 1_200;
        let input = test_stereo_input(frames);

        for (from_rate, to_rate) in rates {
            let expected = resample_stereo(input.clone(), from_rate, to_rate);
            for chunk in [1, 3, 7, 64, 1_024, frames] {
                let actual = streaming_stereo(&input, from_rate, to_rate, chunk);
                assert_eq!(actual, expected, "{from_rate} -> {to_rate}, chunk {chunk}");
            }
        }
    }

    #[test]
    fn streaming_resampler_matches_batch_at_the_hold_last_tail() {
        for (from_rate, to_rate) in [(2, 4), (4, 8)] {
            for frames in 1..=3 {
                let input = test_stereo_input(frames);
                let expected = resample_stereo(input.clone(), from_rate, to_rate);
                for chunk in [1, frames] {
                    assert_eq!(
                        streaming_stereo(&input, from_rate, to_rate, chunk),
                        expected,
                        "{from_rate} -> {to_rate}, {frames} frames, chunk {chunk}"
                    );
                }
                let last = &input[input.len() - 2..];
                assert_eq!(&expected[expected.len() - 2..], last);
            }
        }
    }

    #[test]
    fn streaming_resampler_holds_at_most_one_frame() {
        let mut resampler = StreamingLinearResampler::new(44_100, 48_000, 2, 0);
        for index in 0..256usize {
            let frame = [(index as f32) * 0.25, -((index as f32) * 0.25)];
            resampler.push_frame(&frame);
            // The source side never grows: only the newest frame is kept, and
            // every emitted output sample is already final.
            assert_eq!(resampler.held_source_frames(), 1);
            assert_eq!(&resampler.carry[..2], &frame);
            assert_eq!(resampler.frames_seen as usize, index + 1);
            assert_eq!(resampler.output.len(), resampler.out_index as usize * 2);
        }
    }

    #[test]
    fn decode_stereo_uses_the_reserved_capacity_path() {
        let path = std::env::temp_dir().join(format!(
            "kba-audio-decode-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let frames = [(0, 1_000), (i16::MAX, -1_000), (i16::MIN, 0)];
        write_test_wav(&path, 8_000, &frames);

        let decoded = decode_stereo(&path).expect("decode generated wav");
        let mono = decode_mono(&path, 8_000).expect("decode generated wav as mono");
        let _ = std::fs::remove_file(&path);

        assert_eq!(decoded.sample_rate, 8_000);
        assert_eq!(decoded.samples.len(), frames.len() * 2);
        for (index, (left, right)) in frames.iter().enumerate() {
            let expected_left = *left as f32 / 32_768.0;
            let expected_right = *right as f32 / 32_768.0;
            assert_eq!(decoded.samples[index * 2], expected_left);
            assert_eq!(decoded.samples[index * 2 + 1], expected_right);
            assert_eq!(
                mono[index],
                (expected_left + expected_right) * 0.5,
                "mono frame {index}"
            );
        }
    }

    #[test]
    fn decode_stereo_reports_a_missing_file() {
        let missing = std::env::temp_dir().join("kba-audio-missing-stem.wav");
        let error = decode_stereo(&missing).expect_err("missing file must fail");
        assert!(error.contains("打开"), "error = {error}");
    }

    #[test]
    fn decode_at_rate_matches_decode_then_resample() {
        let path = temp_wav("decode-at-rate");
        let frames = test_wav_frames(800);
        write_test_wav(&path, 8_000, &frames);

        let native = decode_stereo(&path).expect("decode generated wav");
        let expected = resample_stereo(native.samples, native.sample_rate, 48_000);
        let streamed = decode_stereo_at_rate(&path, 48_000).expect("decode and resample");
        let _ = std::fs::remove_file(&path);

        assert_eq!(streamed, expected);
    }

    #[test]
    fn decode_mono_matches_downmix_then_resample() {
        let path = temp_wav("decode-mono");
        let frames = test_wav_frames(800);
        write_test_wav(&path, 8_000, &frames);

        let native = decode_stereo(&path).expect("decode generated wav");
        let downmix: Vec<f32> = native
            .samples
            .chunks_exact(2)
            .map(|frame| (frame[0] + frame[1]) * 0.5)
            .collect();
        let expected = resample_mono(downmix.clone(), native.sample_rate, 48_000);
        let streamed = decode_mono(&path, 48_000).expect("decode and resample");
        let native_mono = decode_mono(&path, 8_000).expect("decode at the native rate");
        let _ = std::fs::remove_file(&path);

        assert_eq!(streamed, expected);
        assert_eq!(native_mono, downmix);
    }

    #[test]
    fn same_rate_decode_is_a_plain_append() {
        let path = temp_wav("same-rate");
        let frames = test_wav_frames(500);
        write_test_wav(&path, 48_000, &frames);

        let native = decode_stereo(&path).expect("decode generated wav");
        let streamed = decode_stereo_at_rate(&path, 48_000).expect("decode at the same rate");
        let mono = decode_mono(&path, 48_000).expect("decode mono at the same rate");
        let _ = std::fs::remove_file(&path);

        assert_eq!(streamed, native.samples);
        assert_eq!(streamed.len(), frames.len() * 2);
        let expected_mono: Vec<f32> = native
            .samples
            .chunks_exact(2)
            .map(|frame| (frame[0] + frame[1]) * 0.5)
            .collect();
        assert_eq!(mono, expected_mono);
    }
}
