//! Recording export: mix the dry vocal with the backing, write WAV/FLAC, and
//! let the shared [`TakeStore`] publish the take. Mixing and encoding stay in
//! this crate; naming, the sidecar and the commit point belong to the store.
//! This module is deliberately device-free so the save pipeline can be tested
//! without an audio stream.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use flacenc::component::{BitRepr, Stream};
use flacenc::error::{Verified, Verify};
#[cfg(test)]
use flacenc::source::MemSource;
use flacenc::source::{Context, Fill, FrameBuf};
use kba_core::scoring::ScoreSummary;
use kba_core::{StagedMedia, TakeDraft, TakeStore};

use crate::mixer::{Mix, pitch_ratio, shifted_stereo};
use crate::state::{RecordingResult, SaveStage};

/// File names used inside the private staging directory. Final names are
/// chosen by [`TakeStore::commit`], never here.
const STAGED_WAV: &str = "mix.wav";
const STAGED_FLAC: &str = "mix.flac";
const STAGED_VOCAL: &str = "vocal.wav";

/// Fallback render/WAV block when FLAC is unavailable; the FLAC path uses the
/// encoder's own fixed block size so its bytes match the stock encoder.
const SAVE_BLOCK_FRAMES: usize = 4096;

/// Monotonic suffix so two saves in one process never share a staging dir.
static NEXT_STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// One take's destination root plus the metadata draft it will commit.
///
/// The directory lives here, not in [`TakeDraft`]: the core draft describes the
/// sidecar and must stay independent of where the store is rooted.
#[derive(Clone)]
pub(crate) struct TakeSession {
    pub(crate) directory: PathBuf,
    pub(crate) draft: TakeDraft,
}

pub(crate) struct PendingTake {
    pub(crate) samples: Arc<Vec<f32>>,
    pub(crate) session: TakeSession,
    pub(crate) start_frame: usize,
    /// True for a normally finished song: save/review the whole timeline.
    /// False for an early finish: keep only the performed range.
    pub(crate) full_song: bool,
    pub(crate) score: Arc<ScoreSummary>,
}

/// One take's dry vocal placed on the mix timeline.
///
/// `frames` frames are written starting at `timeline_start` in the mix, and
/// `vocal`'s first sample belongs at `vocal_start`. A normal finish writes the
/// whole song (`timeline_start = 0`, `frames = mix.frames`) so the skipped
/// intro/outro are silence, expressed by offset instead of a padded copy. An
/// early finish writes only the performed range.
#[derive(Clone, Copy)]
pub(crate) struct SaveInput<'a> {
    pub(crate) vocal: &'a [f32],
    pub(crate) vocal_start: usize,
    pub(crate) timeline_start: usize,
    pub(crate) frames: usize,
}

impl<'a> SaveInput<'a> {
    /// The early-finish shape: the take starts where it was performed and the
    /// output length is the take length.
    #[cfg(test)]
    pub(crate) fn performed(vocal: &'a [f32], start_frame: usize) -> Self {
        Self {
            vocal,
            vocal_start: start_frame,
            timeline_start: start_frame,
            frames: vocal.len(),
        }
    }

    /// The vocal sample at a mix-timeline cursor, or silence outside the take.
    fn vocal_at(&self, cursor: usize) -> f32 {
        if cursor < self.vocal_start {
            return 0.0;
        }
        self.vocal
            .get(cursor - self.vocal_start)
            .copied()
            .unwrap_or(0.0)
    }
}

/// Decides how a pending take maps onto the mix timeline, in one place.
///
/// A normal finish writes the whole song with the take placed at `start_frame`
/// (`timeline_start = 0`), so the skipped intro/outro need no padded copy. An
/// early finish writes only the performed range. In both cases `vocal` stays the
/// take's original slice; if `start_frame` is past the end, or the take runs
/// past the song, the renderer's cursor bounds truncate it without allocating.
pub(crate) fn save_input<'a>(take: &'a PendingTake, total_frames: usize) -> SaveInput<'a> {
    if take.full_song {
        SaveInput {
            vocal: take.samples.as_slice(),
            vocal_start: take.start_frame,
            timeline_start: 0,
            frames: total_frames,
        }
    } else {
        SaveInput {
            vocal: take.samples.as_slice(),
            vocal_start: take.start_frame,
            timeline_start: take.start_frame,
            frames: take.samples.len(),
        }
    }
}

/// Test-only convenience that renders a whole range into one vector. The save
/// pipeline itself never materializes the song; it writes/render one block at a
/// time in [`run_save`].
#[cfg(test)]
pub(crate) fn render_mix(
    dry_vocal: &[f32],
    mix: &Mix,
    start_frame: usize,
    backing_gain: f32,
    vocal_gain: f32,
    pitch_ratio: f32,
    progress: &AtomicU8,
) -> Vec<f32> {
    let input = SaveInput::performed(dry_vocal, start_frame);
    let mut output = Vec::with_capacity(input.frames * 2);
    let mut block = vec![0.0_f32; SAVE_BLOCK_FRAMES.min(input.frames.max(1)) * 2];
    progress.store(5, Ordering::Relaxed);
    let mut start = 0;
    while start < input.frames {
        let frames = SAVE_BLOCK_FRAMES.min(input.frames - start);
        render_block(
            &mut block[..frames * 2],
            &input,
            mix,
            start,
            frames,
            pitch_ratio,
            backing_gain,
            vocal_gain,
        );
        output.extend_from_slice(&block[..frames * 2]);
        let fraction = (start + frames) as f32 / input.frames.max(1) as f32;
        progress.store(5 + (fraction * 50.0) as u8, Ordering::Relaxed);
        start += frames;
    }
    output
}

/// Renders `frames` frames starting at `block_start` into an interleaved stereo
/// buffer. Frames before the take's `vocal_start` carry only the backing, the
/// same values the padded allocation used to hold.
#[allow(clippy::too_many_arguments)]
fn render_block(
    out: &mut [f32],
    input: &SaveInput<'_>,
    mix: &Mix,
    block_start: usize,
    frames: usize,
    ratio: f32,
    backing_gain: f32,
    vocal_gain: f32,
) {
    let unity = (ratio - 1.0).abs() < 0.0001;
    for index in 0..frames {
        let cursor = input.timeline_start + block_start + index;
        let vocal = input.vocal_at(cursor);
        let (left, right) = if unity {
            let offset = cursor * 2;
            (
                mix.instrumental.get(offset).copied().unwrap_or(0.0),
                mix.instrumental.get(offset + 1).copied().unwrap_or(0.0),
            )
        } else {
            shifted_stereo(&mix.instrumental, cursor, ratio, &mix.pitch_window)
        };
        out[index * 2] = (left * backing_gain + vocal * vocal_gain).clamp(-1.0, 1.0);
        out[index * 2 + 1] = (right * backing_gain + vocal * vocal_gain).clamp(-1.0, 1.0);
    }
}

/// Why a save did not produce a take. Cancellation is deliberate and must not
/// be reported as an error to the user.
#[derive(Debug)]
pub(crate) enum SaveError {
    Cancelled,
    Failed(String),
}

#[cfg(test)]
impl SaveError {
    fn message(self) -> String {
        match self {
            Self::Cancelled => "保存已取消".to_string(),
            Self::Failed(error) => error,
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_recording(
    session: &TakeSession,
    dry_vocal: &[f32],
    mix: &Mix,
    start_frame: usize,
    backing_gain: f32,
    vocal_gain: f32,
    save_progress: &AtomicU8,
    save_stage: &AtomicU8,
) -> Result<(RecordingResult, Option<String>), String> {
    save_recording_at(
        session,
        &SaveInput::performed(dry_vocal, start_frame),
        mix,
        backing_gain,
        vocal_gain,
        save_progress,
        save_stage,
        None,
        &open_flac,
    )
}

/// Production save entry used by the Engine worker.
///
/// `progress`, `stage` and `cancelled` are owned by the worker's generation so
/// a superseded job can neither overwrite a newer save's progress nor commit
/// into the new take's state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_recording_cancellable(
    session: &TakeSession,
    input: &SaveInput<'_>,
    mix: &Mix,
    backing_gain: f32,
    vocal_gain: f32,
    progress: &dyn Fn(u8),
    stage: &dyn Fn(SaveStage),
    cancelled: &dyn Fn() -> bool,
) -> Result<(RecordingResult, Option<String>), SaveError> {
    run_save(
        session,
        input,
        mix,
        backing_gain,
        vocal_gain,
        progress,
        stage,
        cancelled,
        None,
        &open_flac,
    )
}

/// FLAC encoding is optional, so the pipeline takes the block encoder opener as
/// a seam: the production path passes [`open_flac`], tests inject a failure
/// without touching the recordings root.
type FlacOpen<'a> = dyn Fn(u16, u32) -> Result<FlacBlockWriter, SaveError> + 'a;

/// Production opener for the block FLAC encoder.
fn open_flac(channels: u16, sample_rate: u32) -> Result<FlacBlockWriter, SaveError> {
    FlacBlockWriter::new(channels, sample_rate)
}

/// The save pipeline with an optional fixed creation stamp.
///
/// `created_unix_ms = None` lets [`TakeStore`] stamp the take with the current
/// time; tests pass `Some(stamp)` to make the allocated id deterministic.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn save_recording_at(
    session: &TakeSession,
    input: &SaveInput<'_>,
    mix: &Mix,
    backing_gain: f32,
    vocal_gain: f32,
    save_progress: &AtomicU8,
    save_stage: &AtomicU8,
    created_unix_ms: Option<u64>,
    open_flac: &FlacOpen<'_>,
) -> Result<(RecordingResult, Option<String>), String> {
    run_save(
        session,
        input,
        mix,
        backing_gain,
        vocal_gain,
        &|value| save_progress.store(value, Ordering::Relaxed),
        &|stage| save_stage.store(stage.code(), Ordering::Relaxed),
        &|| false,
        created_unix_ms,
        open_flac,
    )
    .map_err(SaveError::message)
}

/// Shared body of the save pipeline: render, stage the media, commit.
///
/// The whole song is never materialized. One block loop renders the mix, writes
/// the mixed and dry-vocal WAV blocks, and feeds the same quantized block to the
/// FLAC encoder. Cancellation is checked before the render and at every block,
/// so a shutdown or discard does not wait for a full-song render or encode.
/// `TakeStore::commit` is the commit point: once it returns success the take
/// exists even if a cancel arrives afterwards.
#[allow(clippy::too_many_arguments)]
fn run_save(
    session: &TakeSession,
    input: &SaveInput<'_>,
    mix: &Mix,
    backing_gain: f32,
    vocal_gain: f32,
    progress: &dyn Fn(u8),
    stage: &dyn Fn(SaveStage),
    cancelled: &dyn Fn() -> bool,
    created_unix_ms: Option<u64>,
    open_flac: &FlacOpen<'_>,
) -> Result<(RecordingResult, Option<String>), SaveError> {
    if cancelled() {
        return Err(SaveError::Cancelled);
    }
    std::fs::create_dir_all(&session.directory)
        .map_err(|error| SaveError::Failed(format!("创建录音目录失败: {error}")))?;
    let store = TakeStore::new(session.directory.clone());
    // Stage on the same volume as the store's root so the commit rename works.
    // The guard removes only this save's private directory, never unknown files.
    let staging = StagingDir::create(store.root()).map_err(SaveError::Failed)?;
    let staged_dir = staging.path();
    let staged_wav = staged_dir.join(STAGED_WAV);
    let staged_flac = staged_dir.join(STAGED_FLAC);
    let staged_vocal = staged_dir.join(STAGED_VOCAL);

    let sample_rate = session.draft.sample_rate;
    let frames = input.frames;
    let ratio = pitch_ratio(session.draft.key_shift);

    // Open the FLAC encoder before the shared block loop so one rendered block
    // feeds both formats. A FLAC failure is a warning; the WAV still commits.
    let mut warning = None;
    let mut flac = match open_flac(2, sample_rate) {
        Ok(writer) => Some(writer),
        Err(SaveError::Cancelled) => return Err(SaveError::Cancelled),
        Err(SaveError::Failed(error)) => {
            warning = Some(format!("录音已保存，FLAC 编码失败：{error}"));
            None
        }
    };
    let block_frames = flac
        .as_ref()
        .map(FlacBlockWriter::block_size)
        .unwrap_or(SAVE_BLOCK_FRAMES);

    stage(SaveStage::WritingWav);
    progress(5);
    let mut mixed_wav =
        WavWriter::create(&staged_wav, frames, 2, sample_rate).map_err(SaveError::Failed)?;
    let mut vocal_wav =
        WavWriter::create(&staged_vocal, frames, 1, sample_rate).map_err(SaveError::Failed)?;

    let mut mixed = vec![0.0_f32; block_frames * 2];
    let mut mixed_pcm = Vec::with_capacity(block_frames * 4);
    let mut vocal_pcm = Vec::with_capacity(block_frames * 2);
    let mut flac_pcm: Vec<i16> = Vec::with_capacity(block_frames * 2);

    let mut start = 0;
    while start < frames {
        if cancelled() {
            return Err(SaveError::Cancelled);
        }
        let block = block_frames.min(frames - start);
        render_block(
            &mut mixed[..block * 2],
            input,
            mix,
            start,
            block,
            ratio,
            backing_gain,
            vocal_gain,
        );

        mixed_pcm.clear();
        vocal_pcm.clear();
        flac_pcm.clear();
        for index in 0..block {
            let left = quantize(mixed[index * 2]);
            let right = quantize(mixed[index * 2 + 1]);
            mixed_pcm.extend_from_slice(&left.to_le_bytes());
            mixed_pcm.extend_from_slice(&right.to_le_bytes());
            flac_pcm.push(left);
            flac_pcm.push(right);

            let cursor = input.timeline_start + start + index;
            vocal_pcm.extend_from_slice(&quantize(input.vocal_at(cursor)).to_le_bytes());
        }
        mixed_wav.write_all(&mixed_pcm).map_err(SaveError::Failed)?;
        vocal_wav.write_all(&vocal_pcm).map_err(SaveError::Failed)?;

        if let Some(writer) = flac.as_mut() {
            match writer.push(&flac_pcm, cancelled) {
                Ok(()) => {}
                Err(SaveError::Cancelled) => return Err(SaveError::Cancelled),
                Err(SaveError::Failed(error)) => {
                    warning = Some(format!("录音已保存，FLAC 编码失败：{error}"));
                    flac = None;
                }
            }
        }

        let fraction = (start + block) as f32 / frames.max(1) as f32;
        progress(5 + (fraction * 50.0) as u8);
        start += block;
    }
    // Close both WAV files before the commit rename can move them.
    drop(mixed_wav);
    drop(vocal_wav);
    progress(55);
    if cancelled() {
        return Err(SaveError::Cancelled);
    }
    // The mixed and dry-vocal WAVs are already closed by their writers here;
    // these checkpoints keep the old 58/68/72 progress sequence and leave the
    // FLAC finalization (stream info + file write) under EncodingFlac.
    progress(58);
    progress(68);

    stage(SaveStage::EncodingFlac);
    progress(72);
    let mut flac_written = false;
    if let Some(writer) = flac.take() {
        match writer.finish(&staged_flac, frames, cancelled) {
            Ok(()) => flac_written = true,
            Err(SaveError::Cancelled) => return Err(SaveError::Cancelled),
            Err(SaveError::Failed(error)) => {
                warning = Some(format!("录音已保存，FLAC 编码失败：{error}"));
            }
        }
    }
    if cancelled() {
        return Err(SaveError::Cancelled);
    }

    let mut media = StagedMedia::new(staged_wav.clone()).with_vocal(staged_vocal.clone());
    if flac_written {
        media = media.with_flac(staged_flac.clone());
    }

    stage(SaveStage::Finishing);
    progress(96);

    let duration_ms = frames as u64 * 1000 / session.draft.sample_rate.max(1) as u64;
    // The caller's draft supplies every metadata field; only the facts measured
    // during this save (duration, and the test-only creation stamp) are set here.
    let mut draft = session.draft.clone();
    draft.duration_ms = duration_ms;
    draft.created_unix_ms = created_unix_ms.unwrap_or_default();

    // Last checkpoint before the commit point. A cancel that arrives after the
    // store's rename already succeeded cannot undo this take.
    if cancelled() {
        return Err(SaveError::Cancelled);
    }
    // The sidecar commit is the save's commit point: a failure here is a real
    // error, not a warning, so the UI never claims a take that cannot be listed.
    let record = store
        .commit(&draft, &media)
        .map_err(|error| SaveError::Failed(format!("保存录音失败：{error}")))?;

    Ok((
        RecordingResult {
            wav_path: record.wav_path,
            flac_path: record.flac_path,
            vocal_path: record.vocal_path,
            start_ms: record.sidecar.start_ms,
            duration_ms: record.sidecar.duration_ms,
            sample_rate: record.sidecar.sample_rate,
            points: record.sidecar.points,
            max_points: record.sidecar.max_points,
            scoring_version: record.sidecar.scoring_version,
        },
        warning,
    ))
}

/// A private per-save staging directory under `{root}/.staging/`.
///
/// Dropping it removes that directory and its contents on success, failure or
/// cancellation. Media that `TakeStore::commit` already renamed into the root
/// is untouched; nothing outside this directory is ever deleted.
struct StagingDir(PathBuf);

impl StagingDir {
    fn create(root: &Path) -> Result<Self, String> {
        let base = root.join(".staging");
        std::fs::create_dir_all(&base).map_err(|error| format!("创建录音暂存目录失败: {error}"))?;
        for _ in 0..64 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let unique = format!(
                "{}-{nanos}-{}",
                std::process::id(),
                NEXT_STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
            );
            let path = base.join(unique);
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("创建录音暂存目录失败: {error}")),
            }
        }
        Err("无法创建唯一的录音暂存目录".to_string())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Rounds one clamped sample to 16-bit. The WAV bytes and the FLAC samples come
/// from this same value, so keeping one quantized block for both formats does
/// not change either output.
fn quantize(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
}

/// Streaming WAV writer: the header is sized from the known frame count, then
/// rendered PCM blocks are appended in order.
struct WavWriter {
    file: std::fs::File,
}

impl WavWriter {
    fn create(path: &Path, frames: usize, channels: u16, sample_rate: u32) -> Result<Self, String> {
        let channels = channels.max(1);
        let block_align = channels * 2;
        let data_len = frames
            .checked_mul(block_align as usize)
            .ok_or_else(|| "录音太长，WAV 大小溢出".to_string())?;
        if data_len > u32::MAX as usize - 36 {
            return Err("录音超过 WAV 的 4 GB 上限".to_string());
        }
        let byte_rate = sample_rate * block_align as u32;
        let mut file =
            std::fs::File::create(path).map_err(|error| format!("写入 WAV 失败: {error}"))?;
        let header = (|| -> std::io::Result<()> {
            file.write_all(b"RIFF")?;
            file.write_all(&(36 + data_len as u32).to_le_bytes())?;
            file.write_all(b"WAVE")?;
            file.write_all(b"fmt ")?;
            file.write_all(&16u32.to_le_bytes())?;
            file.write_all(&1u16.to_le_bytes())?;
            file.write_all(&channels.to_le_bytes())?;
            file.write_all(&sample_rate.to_le_bytes())?;
            file.write_all(&byte_rate.to_le_bytes())?;
            file.write_all(&block_align.to_le_bytes())?;
            file.write_all(&16u16.to_le_bytes())?;
            file.write_all(b"data")?;
            file.write_all(&(data_len as u32).to_le_bytes())?;
            Ok(())
        })();
        header.map_err(|error| format!("写入 WAV 失败: {error}"))?;
        Ok(Self { file })
    }

    fn write_all(&mut self, pcm: &[u8]) -> Result<(), String> {
        self.file
            .write_all(pcm)
            .map_err(|error| format!("写入 WAV 失败: {error}"))
    }
}

/// Push-style block FLAC encoder shared by the save pipeline and the
/// slice-based test helper.
///
/// It mirrors `flacenc::encode_with_fixed_block_size`: same config (fixed
/// predictors only), block size, stream info, frame numbering and MD5 context.
/// Feeding the blocks directly avoids the whole-song `i32` buffer while keeping
/// the produced bytes identical to the stock encoder.
struct FlacBlockWriter {
    config: Verified<flacenc::config::Encoder>,
    block_size: usize,
    stream: Stream,
    buffer: (FrameBuf, Context),
    interleaved: Vec<i32>,
    /// Test-only: fail on the `N`-th `push` so the pipeline's mid-encode
    /// degradation can be tested without a real encoder failure.
    #[cfg(test)]
    fail_after: Option<usize>,
    #[cfg(test)]
    pushed: usize,
}

impl FlacBlockWriter {
    fn new(channels: u16, sample_rate: u32) -> Result<Self, SaveError> {
        let channels = channels.max(1) as usize;
        // Fixed predictors only: LPC search dominates encoding time for a full
        // song while the WAV is already the lossless reference copy. This keeps
        // FLAC lossless and much faster to produce.
        let mut encoder = flacenc::config::Encoder::default();
        encoder.subframe_coding.use_lpc = false;
        let config = encoder
            .into_verified()
            .map_err(|error| SaveError::Failed(format!("FLAC 配置错误: {error:?}")))?;
        let block_size = config.block_size;
        let mut stream = Stream::new(sample_rate as usize, channels, 16)
            .map_err(|error| SaveError::Failed(format!("FLAC 配置错误: {error:?}")))?;
        stream
            .stream_info_mut()
            .set_block_sizes(block_size, block_size)
            .map_err(|error| SaveError::Failed(format!("FLAC 配置错误: {error:?}")))?;
        let buffer = (
            FrameBuf::with_size(channels, block_size)
                .map_err(|error| SaveError::Failed(format!("FLAC 配置错误: {error:?}")))?,
            Context::new(16, channels),
        );
        Ok(Self {
            config,
            block_size,
            stream,
            buffer,
            interleaved: Vec::with_capacity(block_size * channels),
            #[cfg(test)]
            fail_after: None,
            #[cfg(test)]
            pushed: 0,
        })
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    /// Test-only: make the encoder fail once `blocks` successful pushes have
    /// happened, exercising the mid-encode warning path.
    #[cfg(test)]
    fn fail_after(mut self, blocks: usize) -> Self {
        self.fail_after = Some(blocks);
        self
    }

    /// Encodes one interleaved block of at most `block_size` frames.
    fn push(&mut self, pcm: &[i16], cancelled: &dyn Fn() -> bool) -> Result<(), SaveError> {
        if cancelled() {
            return Err(SaveError::Cancelled);
        }
        #[cfg(test)]
        {
            if self.fail_after.is_some_and(|limit| self.pushed >= limit) {
                return Err(SaveError::Failed("injected FLAC block failure".to_string()));
            }
            self.pushed += 1;
        }
        self.interleaved.clear();
        self.interleaved
            .extend(pcm.iter().map(|&sample| i32::from(sample)));
        self.buffer
            .fill_interleaved(&self.interleaved)
            .map_err(|error| SaveError::Failed(format!("FLAC 编码错误: {error:?}")))?;
        let frame_number = self
            .buffer
            .1
            .current_frame_number()
            .ok_or_else(|| SaveError::Failed("FLAC 帧号丢失".to_string()))?;
        let encoded = flacenc::encode_fixed_size_frame(
            &self.config,
            &self.buffer.0,
            frame_number,
            self.stream.stream_info(),
        )
        .map_err(|error| SaveError::Failed(format!("FLAC 编码错误: {error:?}")))?;
        self.stream.add_frame(encoded);
        Ok(())
    }

    /// Publishes STREAMINFO (MD5 + total samples) and writes the file.
    fn finish(
        self,
        path: &Path,
        total_samples: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), SaveError> {
        let Self {
            mut stream, buffer, ..
        } = self;
        stream
            .stream_info_mut()
            .set_md5_digest(&buffer.1.md5_digest());
        stream.stream_info_mut().set_total_samples(total_samples);
        if cancelled() {
            return Err(SaveError::Cancelled);
        }
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream
            .write(&mut sink)
            .map_err(|error| SaveError::Failed(format!("FLAC 写入错误: {error:?}")))?;
        if cancelled() {
            return Err(SaveError::Cancelled);
        }
        std::fs::write(path, sink.as_slice())
            .map_err(|error| SaveError::Failed(format!("写入 FLAC 失败: {error}")))
    }
}

/// Test helper: encodes a whole slice block-by-block through the same encoder
/// the pipeline uses, proving the streaming path stays byte-identical to the
/// stock whole-song encoder.
#[cfg(test)]
fn write_flac_cancellable(
    path: &Path,
    samples: &[f32],
    channels: u16,
    sample_rate: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), SaveError> {
    if cancelled() {
        return Err(SaveError::Cancelled);
    }
    let channels = channels.max(1) as usize;
    let frames = samples.len() / channels;
    let mut writer = FlacBlockWriter::new(channels as u16, sample_rate)?;
    let block_size = writer.block_size();
    let mut pcm = Vec::with_capacity(block_size * channels);
    let mut start = 0;
    while start < frames {
        if cancelled() {
            return Err(SaveError::Cancelled);
        }
        let block = block_size.min(frames - start);
        pcm.clear();
        pcm.extend(
            samples[start * channels..(start + block) * channels]
                .iter()
                .map(|&sample| quantize(sample)),
        );
        writer.push(&pcm, cancelled)?;
        start += block;
    }
    writer.finish(path, frames, cancelled)
}

/// Moves the dry vocal earlier by the measured round-trip latency. The take
/// keeps its original length; the freed tail is zero-filled.
pub(crate) fn compensate_latency(mut samples: Vec<f32>, frames: usize) -> Vec<f32> {
    if frames == 0 || samples.is_empty() {
        return samples;
    }
    let length = samples.len();
    if frames >= length {
        // A take shorter than the compensation would otherwise become silent.
        return samples;
    }
    samples.copy_within(frames.., 0);
    samples.truncate(length - frames);
    samples.resize(length, 0.0);
    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine backing plus a sine dry vocal, long enough to be a whole second.
    fn test_sources(sample_rate: u32) -> (Mix, Vec<f32>) {
        let frames = sample_rate as usize;
        let instrumental: Vec<f32> = (0..frames)
            .flat_map(|index| {
                let sample =
                    (std::f32::consts::TAU * 220.0 * index as f32 / sample_rate as f32).sin() * 0.2;
                [sample, sample]
            })
            .collect();
        let mix = Mix {
            instrumental,
            guide: None,
            frames,
            pitch_window: Vec::new(),
        };
        let dry_vocal: Vec<f32> = (0..frames)
            .map(|index| {
                (std::f32::consts::TAU * 330.0 * index as f32 / sample_rate as f32).sin() * 0.3
            })
            .collect();
        (mix, dry_vocal)
    }

    fn test_session(directory: PathBuf, sample_rate: u32, points: u32) -> TakeSession {
        TakeSession {
            directory,
            draft: TakeDraft {
                song_id: "abcdefgh-test-song".to_string(),
                profile: "tester".to_string(),
                title: "Test Take".to_string(),
                artist: "KBA".to_string(),
                start_ms: 0,
                duration_ms: 0,
                sample_rate,
                points,
                max_points: 1_000,
                scoring_version: 2,
                key_shift: 0,
                created_unix_ms: 0,
            },
        }
    }

    fn fresh_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "kba-recording-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ))
    }

    fn pending_take(full_song: bool, start_frame: usize, samples: Vec<f32>) -> PendingTake {
        PendingTake {
            samples: Arc::new(samples),
            session: test_session(PathBuf::from("recordings"), 8_000, 100),
            start_frame,
            full_song,
            score: Arc::new(ScoreSummary::unscored()),
        }
    }

    fn empty_mix(frames: usize) -> Mix {
        Mix {
            instrumental: vec![0.0; frames * 2],
            guide: None,
            frames,
            pitch_window: Vec::new(),
        }
    }

    fn read_wav_i16(path: &Path) -> Vec<i16> {
        let bytes = std::fs::read(path).expect("read wav");
        bytes[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    }

    /// `.staging/` may remain as an empty base directory; no per-save dir does.
    fn assert_staging_clean(root: &Path) {
        let staging = root.join(".staging");
        if staging.exists() {
            let leftovers = std::fs::read_dir(&staging)
                .expect("read staging")
                .flatten()
                .count();
            assert_eq!(leftovers, 0, "staging directory should be cleaned up");
        }
    }

    #[test]
    fn latency_compensation_shifts_vocal_earlier() {
        let samples = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(
            compensate_latency(samples, 2),
            vec![3.0, 4.0, 5.0, 0.0, 0.0]
        );
    }

    #[test]
    fn latency_compensation_keeps_short_takes() {
        let samples = vec![1.0, 2.0];
        assert_eq!(compensate_latency(samples.clone(), 10), samples);
    }

    #[test]
    fn save_input_full_song_uses_the_whole_timeline_without_padding() {
        let take = pending_take(true, 500, vec![0.1, 0.2, 0.3]);
        let input = save_input(&take, 2_000);

        assert_eq!(input.timeline_start, 0);
        assert_eq!(input.frames, 2_000, "writes the whole song timeline");
        assert_eq!(input.vocal_start, 500);
        // The take is referenced, not copied into a padded `Vec` of the song.
        assert_eq!(input.vocal.len(), 3);
        assert_eq!(input.vocal.as_ptr(), take.samples.as_slice().as_ptr());
    }

    #[test]
    fn save_input_early_finish_writes_only_the_performed_range() {
        let take = pending_take(false, 500, vec![0.1, 0.2, 0.3]);
        let input = save_input(&take, 2_000);

        assert_eq!(input.timeline_start, 500);
        assert_eq!(input.vocal_start, 500);
        assert_eq!(input.frames, 3);
        assert_eq!(input.vocal.as_ptr(), take.samples.as_slice().as_ptr());
    }

    #[test]
    fn save_input_truncates_takes_that_run_past_the_song() {
        let mix = empty_mix(2_000);

        // The performance starts after the song ended: no vocal is addressable.
        let past = pending_take(true, 2_500, vec![0.5; 3]);
        let input = save_input(&past, 2_000);
        assert_eq!(input.vocal_start, 2_500);
        assert_eq!(input.frames, 2_000);
        let mut out = vec![0.0_f32; input.frames * 2];
        render_block(&mut out, &input, &mix, 0, input.frames, 1.0, 0.0, 1.0);
        assert!(out.iter().all(|&sample| sample == 0.0));

        // The take is longer than the remaining song: only the timeline is saved.
        let over = pending_take(true, 1_900, vec![0.5; 300]);
        let input = save_input(&over, 2_000);
        assert_eq!(input.frames, 2_000);
        let mut out = vec![0.0_f32; input.frames * 2];
        render_block(&mut out, &input, &mix, 0, input.frames, 1.0, 0.0, 1.0);
        assert_eq!(out[1_899 * 2], 0.0);
        assert_eq!(out[1_900 * 2], 0.5);
        assert_eq!(out[1_999 * 2], 0.5);
    }

    #[test]
    fn save_pipeline_writes_wav_flac_vocal_and_sidecar() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);

        let directory = fresh_root("pipeline");
        let session = test_session(directory.clone(), sample_rate, 900);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());

        let rendered = render_mix(&dry_vocal, &mix, 0, 1.0, 1.0, 1.0, &progress);
        assert_eq!(rendered.len(), dry_vocal.len() * 2);

        let (result, warning) =
            save_recording(&session, &dry_vocal, &mix, 0, 1.0, 1.0, &progress, &stage)
                .expect("save pipeline should succeed without a device");
        assert!(warning.is_none(), "warning = {warning:?}");

        assert!(result.wav_path.exists(), "mixed WAV missing");
        assert!(
            result.flac_path.as_ref().is_some_and(|path| path.exists()),
            "FLAC missing"
        );
        assert!(
            result.vocal_path.as_ref().is_some_and(|path| path.exists()),
            "dry vocal WAV missing"
        );

        // The store is the only source of the id and final names.
        let store = TakeStore::new(directory.clone());
        let listed = store.list();
        assert_eq!(listed.len(), 1, "exactly one committed take");
        let record = &listed[0];
        let stamp = record.sidecar.created_unix_ms;
        assert!(stamp > 0, "timestamp should be set");
        assert_eq!(record.id.as_str(), format!("{stamp}-abcdefgh"));
        assert_eq!(record.sidecar.song_id, "abcdefgh-test-song");
        assert_eq!(record.sidecar.profile, "tester");
        assert_eq!(record.sidecar.title, "Test Take");
        assert_eq!(record.sidecar.artist, "KBA");
        assert_eq!(record.sidecar.points, 900);
        assert_eq!(record.sidecar.max_points, 1_000);
        assert_eq!(record.sidecar.scoring_version, 2);
        assert_eq!(record.sidecar.sample_rate, sample_rate);
        assert_eq!(record.sidecar.duration_ms, 1_000);
        assert_eq!(record.sidecar.start_ms, 0);
        assert_eq!(record.sidecar.wav, format!("{}.wav", record.id));
        assert_eq!(
            record.sidecar.flac.as_deref(),
            Some(format!("{}.flac", record.id).as_str())
        );
        assert_eq!(
            record.sidecar.vocal.as_deref(),
            Some(format!("{}_vocal.wav", record.id).as_str())
        );

        // RecordingResult is the store's projection, including absolute paths.
        assert_eq!(result.wav_path, record.wav_path);
        assert_eq!(result.flac_path, record.flac_path);
        assert_eq!(result.vocal_path, record.vocal_path);
        assert_eq!(result.start_ms, record.sidecar.start_ms);
        assert_eq!(result.duration_ms, record.sidecar.duration_ms);
        assert_eq!(result.sample_rate, record.sidecar.sample_rate);
        assert_eq!(result.points, record.sidecar.points);
        assert_eq!(result.max_points, record.sidecar.max_points);
        assert_eq!(result.scoring_version, record.sidecar.scoring_version);

        // Read back through the store and the raw sidecar.
        let fetched = store.get(record.id.as_str()).expect("get by id");
        assert_eq!(&fetched, record, "get should match list");
        let sidecar_path = directory.join(format!("{}.json", record.id));
        let sidecar: kba_core::RecordingSidecar =
            serde_json::from_str(&std::fs::read_to_string(&sidecar_path).expect("read sidecar"))
                .expect("sidecar should parse as the shared type");
        assert_eq!(sidecar, record.sidecar);

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn draft_fields_are_written_verbatim_to_the_sidecar() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("draft-fields");
        let session = TakeSession {
            directory: directory.clone(),
            draft: TakeDraft {
                song_id: "draft-song".to_string(),
                // An empty profile must survive on disk; the view maps it later.
                profile: String::new(),
                title: "Draft Title".to_string(),
                artist: "Draft Artist".to_string(),
                start_ms: 1_250,
                // Replaced by the measured dry-vocal duration.
                duration_ms: 1,
                sample_rate,
                points: 973,
                max_points: 1_000,
                scoring_version: 2,
                key_shift: 2,
                created_unix_ms: 0,
            },
        };
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());

        let (result, warning) =
            save_recording(&session, &dry_vocal, &mix, 0, 1.0, 1.0, &progress, &stage)
                .expect("save should succeed");
        assert!(warning.is_none(), "warning = {warning:?}");

        let store = TakeStore::new(directory.clone());
        let record = &store.list()[0];
        assert_eq!(record.sidecar.song_id, "draft-song");
        assert_eq!(record.sidecar.profile, "");
        assert_eq!(record.sidecar.title, "Draft Title");
        assert_eq!(record.sidecar.artist, "Draft Artist");
        assert_eq!(record.sidecar.start_ms, 1_250);
        assert_eq!(record.sidecar.duration_ms, 1_000);
        assert_eq!(record.sidecar.sample_rate, sample_rate);
        assert_eq!(record.sidecar.points, 973);
        assert_eq!(record.sidecar.max_points, 1_000);
        assert_eq!(record.sidecar.scoring_version, 2);
        assert_eq!(record.sidecar.key_shift, 2);
        assert_eq!(result.points, 973);
        assert_eq!(result.max_points, 1_000);
        assert_eq!(result.scoring_version, 2);
        assert_eq!(result.start_ms, 1_250);
        assert_eq!(result.duration_ms, 1_000);

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn two_saves_never_overwrite_and_avoid_id_collisions() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("collision");
        let first_session = test_session(directory.clone(), sample_rate, 800);
        let second_session = test_session(directory.clone(), sample_rate, 810);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());
        let stamp = 1_700_000_000_000u64;

        let (first, first_warning) = save_recording_at(
            &first_session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &progress,
            &stage,
            Some(stamp),
            &open_flac,
        )
        .expect("first save should succeed");
        assert!(first_warning.is_none());
        let first_wav = std::fs::read(&first.wav_path).expect("read first wav");

        let (second, second_warning) = save_recording_at(
            &second_session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &progress,
            &stage,
            Some(stamp),
            &open_flac,
        )
        .expect("second save should succeed");
        assert!(second_warning.is_none());

        // Same stamp and song prefix: the store must allocate the next id.
        assert_ne!(first.wav_path, second.wav_path);
        let store = TakeStore::new(directory.clone());
        let listed = store.list();
        assert_eq!(listed.len(), 2, "both takes should be listed");
        let ids: Vec<&str> = listed.iter().map(|record| record.id.as_str()).collect();
        let expected_first = format!("{stamp}-abcdefgh");
        let expected_second = format!("{stamp}-abcdefgh-1");
        assert!(ids.contains(&expected_first.as_str()), "ids = {ids:?}");
        assert!(ids.contains(&expected_second.as_str()), "ids = {ids:?}");

        // The first take is untouched byte-for-byte and still readable.
        assert_eq!(
            std::fs::read(&first.wav_path).expect("read first wav again"),
            first_wav
        );
        let first_record = store
            .get(expected_first.as_str())
            .expect("first take still readable");
        assert_eq!(first_record.sidecar.points, 800);
        let second_record = store
            .get(expected_second.as_str())
            .expect("second take readable");
        assert_eq!(second_record.sidecar.points, 810);
        assert_eq!(
            std::fs::read(&second.wav_path).expect("read second wav"),
            std::fs::read(&first.wav_path).expect("read first wav")
        );

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn flac_failure_still_commits_without_flac() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("flac-failure");
        let session = test_session(directory.clone(), sample_rate, 700);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());
        let stamp = 1_700_000_000_123u64;

        let (result, warning) = save_recording_at(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &progress,
            &stage,
            Some(stamp),
            &|_, _| Err(SaveError::Failed("injected FLAC failure".to_string())),
        )
        .expect("a missing FLAC must not fail the save");

        let warning = warning.expect("FLAC failure should be reported as a warning");
        assert!(warning.contains("FLAC"), "warning = {warning}");
        assert!(result.wav_path.exists(), "mixed WAV must still be saved");
        assert!(
            result.vocal_path.as_ref().is_some_and(|path| path.exists()),
            "dry vocal must still be saved"
        );
        assert!(result.flac_path.is_none(), "FLAC should degrade to None");

        let store = TakeStore::new(directory.clone());
        let listed = store.list();
        assert_eq!(listed.len(), 1, "take should be committed");
        let record = &listed[0];
        assert_eq!(record.id.as_str(), format!("{stamp}-abcdefgh"));
        assert!(record.sidecar.flac.is_none());
        assert!(record.flac_path.is_none());
        assert!(!directory.join(format!("{}.flac", record.id)).exists());

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn sidecar_commit_failure_is_an_error_and_cleans_staging() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("commit-failure");
        let session = test_session(directory.clone(), sample_rate, 600);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());
        let stamp = 1_700_000_000_456u64;

        // A directory at the temporary sidecar path makes the store's atomic
        // sidecar write fail after the media has been moved into the root.
        std::fs::create_dir_all(&directory).expect("create root");
        std::fs::create_dir(directory.join(format!("{}-abcdefgh.json.tmp", stamp)))
            .expect("block the sidecar temp path");

        let error = save_recording_at(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &progress,
            &stage,
            Some(stamp),
            &open_flac,
        )
        .expect_err("a sidecar failure must be a hard error");
        assert!(error.contains("保存录音失败"), "error = {error}");

        // Nothing was published under a take id, and no staged media is left.
        let store = TakeStore::new(directory.clone());
        assert!(store.list().is_empty(), "no take should be listed");
        for name in [
            format!("{stamp}-abcdefgh.wav"),
            format!("{stamp}-abcdefgh.flac"),
            format!("{stamp}-abcdefgh_vocal.wav"),
            format!("{stamp}-abcdefgh.json"),
        ] {
            assert!(
                !directory.join(&name).exists(),
                "{name} should not be published"
            );
        }
        assert_staging_clean(&directory);

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancelled_save_does_not_commit_and_leaves_no_staging() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("cancelled");
        let session = test_session(directory.clone(), sample_rate, 500);

        let error = save_recording_cancellable(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &|_| {},
            &|_| {},
            &|| true,
        )
        .expect_err("an already-cancelled save must abort");
        assert!(matches!(error, SaveError::Cancelled));

        let store = TakeStore::new(directory.clone());
        assert!(store.list().is_empty(), "a cancelled save must not commit");
        assert_staging_clean(&directory);

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancel_after_mixing_stops_before_the_commit() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("cancel-late");
        let session = test_session(directory.clone(), sample_rate, 500);
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // Cancel as soon as the mix reaches 55 %: WAV/FLAC/commit must not run.
        let error = save_recording_cancellable(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &|value| {
                if value >= 55 {
                    cancel.store(true, Ordering::Release);
                }
            },
            &|_| {},
            &|| cancel.load(Ordering::Acquire),
        )
        .expect_err("the cancelled save must abort before commit");
        assert!(matches!(error, SaveError::Cancelled));

        assert!(
            TakeStore::new(directory.clone()).list().is_empty(),
            "cancelled take must not be published"
        );
        assert_staging_clean(&directory);

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn save_progress_and_stages_are_monotonic_and_reach_finishing() {
        use std::sync::Mutex;

        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("progress");
        let session = test_session(directory.clone(), sample_rate, 500);
        let progress = Mutex::new(Vec::new());
        let stages = Mutex::new(Vec::new());

        save_recording_cancellable(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &|value| progress.lock().unwrap().push(value),
            &|stage| stages.lock().unwrap().push(stage.code()),
            &|| false,
        )
        .expect("save should succeed");

        let values = progress.lock().unwrap().clone();
        assert_eq!(values.first().copied(), Some(5));
        assert!(
            values.windows(2).all(|pair| pair[0] <= pair[1]),
            "progress regressed: {values:?}"
        );
        for expected in [55, 58, 68, 72, 96] {
            assert!(values.contains(&expected), "missing {expected}: {values:?}");
        }
        assert_eq!(values.last().copied(), Some(96));

        let stages = stages.lock().unwrap().clone();
        assert!(
            stages.windows(2).all(|pair| pair[0] <= pair[1]),
            "stages regressed: {stages:?}"
        );
        assert_eq!(stages.last().copied(), Some(SaveStage::Finishing.code()));

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancellable_flac_matches_the_standard_encoder() {
        let sample_rate = 8_000u32;
        let (mix, _) = test_sources(sample_rate);
        let directory = fresh_root("flac-equivalence");
        std::fs::create_dir_all(&directory).expect("create test root");
        let path = directory.join("custom.flac");

        write_flac_cancellable(&path, &mix.instrumental, 2, sample_rate, &|| false)
            .expect("cancellable FLAC should encode");
        let custom = std::fs::read(&path).expect("read custom flac");
        assert_eq!(&custom[..4], b"fLaC", "missing FLAC marker");

        // The block-by-block encoder must be byte-identical to the stock
        // whole-song encoder it replaces.
        let pcm: Vec<i32> = mix
            .instrumental
            .iter()
            .map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i32)
            .collect();
        let mut encoder = flacenc::config::Encoder::default();
        encoder.subframe_coding.use_lpc = false;
        let config = encoder.into_verified().expect("valid FLAC config");
        let source = MemSource::from_samples(&pcm, 2, 16, sample_rate as usize);
        let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
            .expect("stock encoder");
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).expect("write stock flac");
        assert_eq!(custom, sink.as_slice());

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn final_partial_block_matches_the_stock_encoder() {
        let sample_rate = 8_000u32;
        let (mix, _) = test_sources(sample_rate);
        // Not a multiple of the 4096-frame FLAC block: the last block is short.
        let frames = 4_500usize;
        let vocal: Vec<f32> = (0..frames)
            .map(|index| (index as f32 * 0.003).sin() * 0.2)
            .collect();
        let directory = fresh_root("partial-block");
        let session = test_session(directory.clone(), sample_rate, 400);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());

        let (result, warning) =
            save_recording(&session, &vocal, &mix, 0, 1.0, 1.0, &progress, &stage)
                .expect("save should succeed");
        assert!(warning.is_none(), "warning = {warning:?}");

        // WAV header + exactly the requested frames, including the last block.
        let wav = std::fs::read(&result.wav_path).expect("read mixed wav");
        assert_eq!(wav.len(), 44 + frames * 2 * 2, "WAV data length");
        let pcm: Vec<i32> = wav[44..]
            .chunks_exact(2)
            .map(|pair| i32::from(i16::from_le_bytes([pair[0], pair[1]])))
            .collect();

        // The FLAC must be the stock encoder's output over the same PCM, which
        // proves the streamed WAV and FLAC blocks agree and the short final
        // block is encoded exactly like the whole-song path.
        let mut encoder = flacenc::config::Encoder::default();
        encoder.subframe_coding.use_lpc = false;
        let config = encoder.into_verified().expect("valid FLAC config");
        let source = MemSource::from_samples(&pcm, 2, 16, sample_rate as usize);
        let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
            .expect("stock encoder");
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).expect("write stock flac");
        let flac = std::fs::read(result.flac_path.clone().expect("flac path")).expect("read flac");
        assert_eq!(flac, sink.as_slice(), "partial block FLAC mismatch");

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn full_song_padding_is_expressed_by_offset_not_a_padded_copy() {
        let sample_rate = 8_000u32;
        let frames = 10usize;
        let mix = Mix {
            instrumental: vec![0.0; frames * 2],
            guide: None,
            frames,
            pitch_window: Vec::new(),
        };
        let vocal = vec![0.5_f32, -0.5, 0.25];
        let directory = fresh_root("full-song-padding");
        let session = test_session(directory.clone(), sample_rate, 100);
        // The take starts at frame 4 of a 10-frame song; the rest is silence.
        let input = SaveInput {
            vocal: &vocal,
            vocal_start: 4,
            timeline_start: 0,
            frames,
        };

        let (result, warning) =
            save_recording_cancellable(&session, &input, &mix, 0.0, 1.0, &|_| {}, &|_| {}, &|| {
                false
            })
            .expect("full-song save should succeed");
        assert!(warning.is_none(), "warning = {warning:?}");

        let expected = |frame: usize| match frame {
            4 => quantize(0.5),
            5 => quantize(-0.5),
            6 => quantize(0.25),
            _ => 0,
        };

        let wav = std::fs::read(&result.wav_path).expect("read mixed wav");
        let stereo: Vec<i16> = wav[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(stereo.len(), frames * 2);
        for frame in 0..frames {
            assert_eq!(stereo[frame * 2], expected(frame), "left frame {frame}");
            assert_eq!(
                stereo[frame * 2 + 1],
                expected(frame),
                "right frame {frame}"
            );
        }

        // The dry-vocal WAV gets the same padded timeline, not only the take.
        let vocal_wav =
            std::fs::read(result.vocal_path.clone().expect("vocal path")).expect("read vocal wav");
        let mono: Vec<i16> = vocal_wav[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(mono.len(), frames);
        for (frame, &sample) in mono.iter().enumerate() {
            assert_eq!(sample, expected(frame), "vocal frame {frame}");
        }
        assert_eq!(
            result.duration_ms,
            frames as u64 * 1000 / sample_rate as u64
        );

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancel_between_blocks_stops_before_the_next_render() {
        use std::sync::Mutex;

        let sample_rate = 8_000u32;
        let (mix, _) = test_sources(sample_rate);
        let frames = 12_000usize;
        let vocal: Vec<f32> = (0..frames)
            .map(|index| (index as f32 * 0.002).sin() * 0.2)
            .collect();
        let directory = fresh_root("cancel-blocks");
        let session = test_session(directory.clone(), sample_rate, 500);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());

        let error = save_recording_cancellable(
            &session,
            &SaveInput::performed(&vocal, 0),
            &mix,
            1.0,
            1.0,
            &|value| {
                seen.lock().unwrap().push(value);
                // The second 4096-frame block reports 39 %; cancel there.
                if value >= 35 {
                    cancel.store(true, Ordering::Release);
                }
            },
            &|_| {},
            &|| cancel.load(Ordering::Acquire),
        )
        .expect_err("the save must stop between blocks");
        assert!(matches!(error, SaveError::Cancelled));

        let seen = seen.into_inner().unwrap();
        assert_eq!(
            seen.last().copied(),
            Some(39),
            "should stop after the second block: {seen:?}"
        );
        assert!(
            seen.iter().all(|&value| value < 55),
            "a block rendered after cancellation: {seen:?}"
        );
        assert!(TakeStore::new(directory.clone()).list().is_empty());
        assert_staging_clean(&directory);

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn early_finish_places_the_take_at_its_start_frame() {
        let sample_rate = 8_000u32;
        let total_frames = 1_000usize;
        let start_frame = 500usize;
        let take_frames = 100usize;
        let instrumental: Vec<f32> = (0..total_frames)
            .flat_map(|frame| {
                let left = frame as f32 / 2_000.0;
                [left, -left]
            })
            .collect();
        let mix = Mix {
            instrumental,
            guide: None,
            frames: total_frames,
            pitch_window: Vec::new(),
        };
        let take: Vec<f32> = (0..take_frames)
            .map(|index| 0.25 + index as f32 * 0.001)
            .collect();
        let directory = fresh_root("early-offset");
        let session = test_session(directory.clone(), sample_rate, 300);

        let (result, warning) = save_recording_cancellable(
            &session,
            &SaveInput::performed(&take, start_frame),
            &mix,
            1.0,
            // Mute the vocal in the mix so the first frame is pure backing.
            0.0,
            &|_| {},
            &|_| {},
            &|| false,
        )
        .expect("early save should succeed");
        assert!(warning.is_none(), "warning = {warning:?}");

        let wav = std::fs::read(&result.wav_path).expect("read mixed wav");
        assert_eq!(wav.len(), 44 + take_frames * 2 * 2);
        let mixed = read_wav_i16(&result.wav_path);
        assert_eq!(mixed[0], quantize(500.0 / 2_000.0));
        assert_eq!(mixed[1], quantize(-500.0 / 2_000.0));

        // The dry-vocal WAV starts at take[0], not at the song's front.
        let vocal = read_wav_i16(result.vocal_path.as_deref().expect("vocal path"));
        assert_eq!(vocal.len(), take_frames);
        assert_eq!(vocal[0], quantize(take[0]));

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn full_song_partial_blocks_match_the_stock_flac() {
        let sample_rate = 8_000u32;
        // 4500 is not a multiple of the 4096-frame FLAC block.
        let total_frames = 4_500usize;
        let start_frame = 1_000usize;
        let take: Vec<f32> = (0..600)
            .map(|index| (index as f32 * 0.02).sin() * 0.3)
            .collect();
        let instrumental: Vec<f32> = (0..total_frames)
            .flat_map(|frame| {
                let sample = (frame as f32 * 0.01).sin() * 0.2;
                [sample, -sample]
            })
            .collect();
        let mix = Mix {
            instrumental,
            guide: None,
            frames: total_frames,
            pitch_window: Vec::new(),
        };
        let directory = fresh_root("full-song-partial-flac");
        let session = test_session(directory.clone(), sample_rate, 600);
        let input = SaveInput {
            vocal: &take,
            vocal_start: start_frame,
            timeline_start: 0,
            frames: total_frames,
        };

        let (result, warning) =
            save_recording_cancellable(&session, &input, &mix, 1.0, 1.0, &|_| {}, &|_| {}, &|| {
                false
            })
            .expect("full-song save should succeed");
        assert!(warning.is_none(), "warning = {warning:?}");

        let wav = std::fs::read(&result.wav_path).expect("read mixed wav");
        assert_eq!(wav.len(), 44 + total_frames * 2 * 2);
        let pcm: Vec<i32> = read_wav_i16(&result.wav_path)
            .into_iter()
            .map(i32::from)
            .collect();

        let mut encoder = flacenc::config::Encoder::default();
        encoder.subframe_coding.use_lpc = false;
        let config = encoder.into_verified().expect("valid FLAC config");
        let source = MemSource::from_samples(&pcm, 2, 16, sample_rate as usize);
        let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
            .expect("stock encoder");
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).expect("write stock flac");
        let flac = std::fs::read(result.flac_path.clone().expect("flac path")).expect("read flac");
        assert_eq!(
            flac,
            sink.as_slice(),
            "full-song partial block FLAC mismatch"
        );

        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn flac_failure_after_the_first_block_still_commits_the_wav() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("flac-block-failure");
        let session = test_session(directory.clone(), sample_rate, 700);
        let progress = AtomicU8::new(0);
        let stage = AtomicU8::new(SaveStage::Mixing.code());
        let stamp = 1_700_000_000_321u64;

        let (result, warning) = save_recording_at(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &progress,
            &stage,
            Some(stamp),
            &|channels, rate| FlacBlockWriter::new(channels, rate).map(|w| w.fail_after(1)),
        )
        .expect("a mid-encode FLAC failure must not fail the save");

        let warning = warning.expect("FLAC failure should be a warning");
        assert!(warning.contains("FLAC"), "warning = {warning}");
        assert!(result.flac_path.is_none(), "FLAC should degrade to None");
        // The first block encoded, the second failed: the WAV is still complete.
        let wav = std::fs::read(&result.wav_path).expect("read mixed wav");
        assert_eq!(wav.len(), 44 + dry_vocal.len() * 2 * 2);

        let listed = TakeStore::new(directory.clone()).list();
        assert_eq!(listed.len(), 1, "the take must still commit");
        assert!(listed[0].sidecar.flac.is_none());
        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn cancel_during_flac_finalize_aborts_before_commit() {
        let sample_rate = 8_000u32;
        let (mix, dry_vocal) = test_sources(sample_rate);
        let directory = fresh_root("cancel-finish");
        let session = test_session(directory.clone(), sample_rate, 500);
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // The stage callback fires just before `FlacBlockWriter::finish`, which
        // polls the same cancellation flag before serializing the stream.
        let error = save_recording_cancellable(
            &session,
            &SaveInput::performed(&dry_vocal, 0),
            &mix,
            1.0,
            1.0,
            &|_| {},
            &|stage| {
                if stage == SaveStage::EncodingFlac {
                    cancel.store(true, Ordering::Release);
                }
            },
            &|| cancel.load(Ordering::Acquire),
        )
        .expect_err("cancel inside FLAC finalize must abort");
        assert!(matches!(error, SaveError::Cancelled));

        assert!(
            TakeStore::new(directory.clone()).list().is_empty(),
            "a finalized-but-cancelled take must not commit"
        );
        assert_staging_clean(&directory);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
