//! State shared between the UI thread and the audio control thread.
//!
//! `Shared` holds every atomic/mutex the UI can observe. The audio thread owns
//! the transitions; the UI only reads a `PlayerSnapshot` built here. The
//! snapshot is a grouped projection of `Shared`; the atomics and locks stay
//! flat so the real-time paths keep their single-load reads.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kba_core::Gains;

use crate::latency::{DEFAULT_MIC_LATENCY_MS, cancel_latency_test};
use crate::recording::PendingTake;

pub(crate) const STATUS_IDLE: u8 = 0;
pub(crate) const STATUS_LOADING: u8 = 1;
pub(crate) const STATUS_READY: u8 = 2;
pub(crate) const STATUS_ERROR: u8 = 3;

pub(crate) const LEVEL_COUNT: usize = 48;

/// A failure reported by the audio engine.
///
/// `Display` returns the raw message only; the UI adds its own Chinese prefix
/// (for example `保存失败：{error}`), so this type never duplicates it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// The audio control thread stopped or failed internally.
    Engine(String),
    /// Loading a song, preview or saved review failed.
    Load(String),
    /// Microphone setup or device selection failed.
    Microphone(String),
    /// Recording, take export or saving failed.
    Recording(String),
    /// Latency calibration failed.
    Latency(String),
}

impl EngineError {
    /// The original message without any UI prefix.
    pub fn message(&self) -> &str {
        match self {
            Self::Engine(message)
            | Self::Load(message)
            | Self::Microphone(message)
            | Self::Recording(message)
            | Self::Latency(message) => message,
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for EngineError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerStatus {
    #[default]
    Idle,
    Loading,
    Ready,
    Error,
}

impl PlayerStatus {
    pub(crate) fn from_code(code: u8) -> Self {
        match code {
            STATUS_LOADING => Self::Loading,
            STATUS_READY => Self::Ready,
            STATUS_ERROR => Self::Error,
            _ => Self::Idle,
        }
    }
}

/// Stage of the take export shown while `saving_recording` is true.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SaveStage {
    #[default]
    Mixing,
    WritingWav,
    EncodingFlac,
    Finishing,
}

impl SaveStage {
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Mixing => 0,
            Self::WritingWav => 1,
            Self::EncodingFlac => 2,
            Self::Finishing => 3,
        }
    }

    pub(crate) fn from_code(code: u8) -> Self {
        match code {
            1 => Self::WritingWav,
            2 => Self::EncodingFlac,
            3 => Self::Finishing,
            _ => Self::Mixing,
        }
    }
}

use kba_core::scoring::{ScorePlan, ScoreSummary};

use crate::rhythm::Onset;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingResult {
    pub wav_path: PathBuf,
    pub flac_path: Option<PathBuf>,
    pub vocal_path: Option<PathBuf>,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub points: u32,
    pub max_points: u32,
    pub scoring_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeSummary {
    pub start_ms: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
    /// Review timeline range, relative to the song.
    pub preview_start_ms: u64,
    pub preview_end_ms: u64,
    pub score: Arc<ScoreSummary>,
}

/// One precomputed reference pitch sample. The whole song is analyzed once
/// after loading, so the graph can show upcoming guide notes before playback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReferencePitchPoint {
    pub position_ms: u64,
    pub hz: Option<f32>,
}

/// Reopens a saved take for remixing: backing + its dry vocal file.
#[derive(Clone, Debug)]
pub struct ReviewLoad {
    pub instrumental: PathBuf,
    pub vocals: Option<PathBuf>,
    pub vocal_path: PathBuf,
    pub start_ms: u64,
    pub directory: PathBuf,
    pub song_id: String,
    /// Singer/profile that saved the original take.
    pub profile: String,
    pub title: String,
    pub artist: String,
    /// Semitones the take was sung in; the backing is shifted to match.
    pub key_shift: i32,
    /// Scoring stored with the original work, preserved through a remix.
    pub points: u32,
    pub max_points: u32,
    pub scoring_version: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransportSnapshot {
    pub status: PlayerStatus,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub output_device: String,
    /// Increments whenever a new song/preview finishes loading.
    pub load_serial: u64,
    /// Why the last load failed, when it did.
    pub error: Option<EngineError>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MicrophoneSnapshot {
    pub device: Option<String>,
    pub available: bool,
    /// Last microphone setup error, such as a missing selected device.
    pub error: Option<EngineError>,
    /// Round-trip latency compensation in milliseconds.
    pub latency_ms: u32,
    /// True while the calibration click/measurement is running.
    pub test_running: bool,
    /// Last measured round-trip latency, when the test found the click.
    pub test_result_ms: Option<u32>,
    /// Why the last latency test failed, when it did.
    pub test_error: Option<EngineError>,
    pub monitoring: bool,
}

impl Default for MicrophoneSnapshot {
    fn default() -> Self {
        Self {
            device: None,
            available: false,
            error: None,
            latency_ms: DEFAULT_MIC_LATENCY_MS,
            test_running: false,
            test_result_ms: None,
            test_error: None,
            monitoring: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixSnapshot {
    pub gains: Gains,
    pub review_backing: f32,
    pub review_vocal: f32,
    /// Current live key change in semitones.
    pub key_shift: i32,
    pub levels: Vec<f32>,
}

impl Default for MixSnapshot {
    fn default() -> Self {
        Self {
            gains: Gains::default(),
            review_backing: 1.0,
            review_vocal: 1.0,
            key_shift: 0,
            levels: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TakeSnapshot {
    pub recording: bool,
    pub recording_ms: u64,
    pub saving: bool,
    /// 0..=100 export progress while saving.
    pub save_progress: u8,
    pub save_stage: SaveStage,
    pub pending: Option<TakeSummary>,
    pub previewing: bool,
    pub last: Option<RecordingResult>,
    pub error: Option<EngineError>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PitchSnapshot {
    /// Latest microphone fundamental, when a clear pitch was detected.
    pub mic_hz: Option<f32>,
    /// Song position the microphone pitch belongs to after latency
    /// compensation. The UI plots the singer's pitch here so it lines up with
    /// the guide instead of trailing it by the input/output latency.
    pub mic_position_ms: u64,
    /// Increments for every new pitch measurement. The UI uses it to add one
    /// graph point per measurement instead of duplicating the previous value
    /// across several frames, which used to make the graph look delayed.
    pub mic_serial: u64,
    /// Guide/original reference fundamental at the current playhead.
    pub reference_hz: Option<f32>,
    /// A microphone and a reference track are both available for scoring.
    pub available: bool,
    /// The whole-song reference pitch track finished analyzing.
    pub reference_ready: bool,
    /// Changes whenever a new song starts loading; used to refresh UI data.
    pub reference_generation: u64,
    /// False when scoring falls back to the original mix (no vocal stem).
    pub reference_is_guide: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScoreSnapshot {
    /// The app supplied a plan for this song.
    pub ready: bool,
    pub summary: Arc<ScoreSummary>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerSnapshot {
    pub transport: TransportSnapshot,
    pub microphone: MicrophoneSnapshot,
    pub mix: MixSnapshot,
    pub take: TakeSnapshot,
    pub pitch: PitchSnapshot,
    pub score: ScoreSnapshot,
}

impl PlayerSnapshot {
    /// The first error the UI should show, in the order transport → microphone
    /// → take. Retained per-field errors stay available on their group too.
    pub fn current_error(&self) -> Option<&EngineError> {
        self.transport
            .error
            .as_ref()
            .or(self.microphone.error.as_ref())
            .or(self.take.error.as_ref())
    }
}

pub(crate) struct Shared {
    pub(crate) status: AtomicU8,
    pub(crate) playing: AtomicBool,
    pub(crate) cursor: AtomicUsize,
    pub(crate) total_frames: AtomicUsize,
    pub(crate) sample_rate: AtomicU32,
    pub(crate) load_serial: AtomicU64,
    pub(crate) instrumental_gain: AtomicU32,
    pub(crate) guide_gain: AtomicU32,
    pub(crate) mic_gain: AtomicU32,
    pub(crate) review_backing_gain: AtomicU32,
    pub(crate) review_vocal_gain: AtomicU32,
    pub(crate) key_shift: AtomicI32,
    pub(crate) mic_monitor: AtomicBool,
    pub(crate) mic_available: AtomicBool,
    pub(crate) output_device: Mutex<String>,
    pub(crate) mic_device: Mutex<Option<String>>,
    pub(crate) preferred_mic: Mutex<Option<String>>,
    pub(crate) mic_error: Mutex<Option<String>>,
    pub(crate) mic_latency_ms: AtomicU32,
    pub(crate) latency_test_running: AtomicBool,
    pub(crate) latency_test_clicked: AtomicBool,
    pub(crate) latency_test_countdown: AtomicUsize,
    pub(crate) latency_test_click_remaining: AtomicUsize,
    pub(crate) latency_test_click_mic_total: AtomicUsize,
    pub(crate) latency_test_peak_mic_total: AtomicUsize,
    pub(crate) latency_test_peak_amp: AtomicU32,
    pub(crate) latency_test_result_ms: AtomicI32,
    pub(crate) latency_test_error: Mutex<Option<String>>,
    pub(crate) mic_total_frames: AtomicUsize,
    pub(crate) error: Mutex<Option<String>>,
    pub(crate) recording: AtomicBool,
    pub(crate) saving_recording: AtomicBool,
    pub(crate) save_progress: AtomicU8,
    pub(crate) save_stage: AtomicU8,
    /// Epoch for the save worker. Every new save allocates a generation; a
    /// worker may only touch `pending_take`/preview/last-recording while its
    /// generation is still current. Cancelling a save advances it too, so a
    /// worker that finishes during a Load/discard cannot publish stale state.
    pub(crate) save_generation: AtomicU64,
    /// Cooperative cancellation request for the active save worker.
    pub(crate) save_cancel: AtomicBool,
    /// Serializes save state transitions between the control thread and the
    /// worker: applying a finished job and cancelling/starting one cannot
    /// interleave halfway through a publish.
    pub(crate) save_lock: Mutex<()>,
    pub(crate) record_frames: AtomicUsize,
    pub(crate) record_start_frame: AtomicUsize,
    /// Recording is ignored before this frame, so pause/resume can replay a
    /// run-up without overwriting the already recorded earlier part.
    pub(crate) record_gate_frame: AtomicUsize,
    pub(crate) record_sample_rate: AtomicU32,
    /// Captured monotonic samples. `begin_recording` clears it and reserves
    /// the whole take up front; the output callback only pushes, so it must
    /// never have to grow (realloc) on the audio thread.
    pub(crate) record_buffer: Mutex<Vec<f32>>,
    pub(crate) last_recording: Mutex<Option<RecordingResult>>,
    pub(crate) recording_error: Mutex<Option<String>>,
    pub(crate) pending_take: Mutex<Option<Arc<PendingTake>>>,
    pub(crate) preview_source: Mutex<Option<Arc<PreviewSource>>>,
    pub(crate) previewing: AtomicBool,
    pub(crate) levels: Mutex<VecDeque<f32>>,
    pub(crate) mic_sample_rate: AtomicU32,
    pub(crate) mic_pitch_hz: AtomicU32,
    pub(crate) mic_pitch_position_ms: AtomicU64,
    pub(crate) mic_pitch_serial: AtomicU64,
    pub(crate) reference_pitch_hz: AtomicU32,
    pub(crate) pitch_reference_is_guide: AtomicBool,
    pub(crate) reference_track: Mutex<Option<Arc<Vec<ReferencePitchPoint>>>>,
    pub(crate) reference_onsets: Mutex<Option<Arc<Vec<Onset>>>>,
    pub(crate) reference_track_generation: AtomicU64,
    pub(crate) reference_track_ready: AtomicBool,
    pub(crate) score_plan: Mutex<Option<ScorePlan>>,
    pub(crate) score_snapshot: Mutex<ScoreSnapshot>,
}

pub(crate) struct PreviewSource {
    pub(crate) vocal: Arc<Vec<f32>>,
    /// Song frame where the dry vocal starts; earlier frames are silent.
    pub(crate) start_frame: usize,
    /// Song frame where review playback starts.
    pub(crate) play_start_frame: usize,
    /// Song frame where review playback stops.
    pub(crate) end_frame: usize,
    pub(crate) key_shift: i32,
}

impl Default for Shared {
    fn default() -> Self {
        let gains = Gains::default();
        Self {
            status: AtomicU8::new(STATUS_IDLE),
            playing: AtomicBool::new(false),
            cursor: AtomicUsize::new(0),
            total_frames: AtomicUsize::new(0),
            sample_rate: AtomicU32::new(0),
            load_serial: AtomicU64::new(0),
            instrumental_gain: AtomicU32::new(gains.instrumental.to_bits()),
            guide_gain: AtomicU32::new(gains.guide.to_bits()),
            mic_gain: AtomicU32::new(gains.microphone.to_bits()),
            review_backing_gain: AtomicU32::new(1.0_f32.to_bits()),
            review_vocal_gain: AtomicU32::new(1.0_f32.to_bits()),
            key_shift: AtomicI32::new(0),
            mic_monitor: AtomicBool::new(false),
            mic_available: AtomicBool::new(false),
            output_device: Mutex::new(String::new()),
            mic_device: Mutex::new(None),
            preferred_mic: Mutex::new(None),
            mic_error: Mutex::new(None),
            mic_latency_ms: AtomicU32::new(DEFAULT_MIC_LATENCY_MS),
            latency_test_running: AtomicBool::new(false),
            latency_test_clicked: AtomicBool::new(false),
            latency_test_countdown: AtomicUsize::new(0),
            latency_test_click_remaining: AtomicUsize::new(0),
            latency_test_click_mic_total: AtomicUsize::new(0),
            latency_test_peak_mic_total: AtomicUsize::new(0),
            latency_test_peak_amp: AtomicU32::new(0),
            latency_test_result_ms: AtomicI32::new(-1),
            latency_test_error: Mutex::new(None),
            mic_total_frames: AtomicUsize::new(0),
            error: Mutex::new(None),
            recording: AtomicBool::new(false),
            saving_recording: AtomicBool::new(false),
            save_progress: AtomicU8::new(0),
            save_stage: AtomicU8::new(SaveStage::Mixing.code()),
            save_generation: AtomicU64::new(0),
            save_cancel: AtomicBool::new(false),
            save_lock: Mutex::new(()),
            record_frames: AtomicUsize::new(0),
            record_start_frame: AtomicUsize::new(0),
            record_gate_frame: AtomicUsize::new(0),
            record_sample_rate: AtomicU32::new(0),
            record_buffer: Mutex::new(Vec::new()),
            last_recording: Mutex::new(None),
            recording_error: Mutex::new(None),
            pending_take: Mutex::new(None),
            preview_source: Mutex::new(None),
            previewing: AtomicBool::new(false),
            levels: Mutex::new(VecDeque::with_capacity(LEVEL_COUNT)),
            mic_sample_rate: AtomicU32::new(0),
            mic_pitch_hz: AtomicU32::new(0),
            mic_pitch_position_ms: AtomicU64::new(0),
            mic_pitch_serial: AtomicU64::new(0),
            reference_pitch_hz: AtomicU32::new(0),
            pitch_reference_is_guide: AtomicBool::new(false),
            reference_track: Mutex::new(None),
            reference_onsets: Mutex::new(None),
            reference_track_generation: AtomicU64::new(0),
            reference_track_ready: AtomicBool::new(false),
            score_plan: Mutex::new(None),
            score_snapshot: Mutex::new(ScoreSnapshot::default()),
        }
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Reads every public field once. Called from the UI thread.
    pub(crate) fn snapshot(&self) -> PlayerSnapshot {
        let status = PlayerStatus::from_code(self.status.load(Ordering::Acquire));
        let sample_rate = self.sample_rate.load(Ordering::Relaxed);
        let cursor = self.cursor.load(Ordering::Relaxed);
        let total = self.total_frames.load(Ordering::Relaxed);
        let recording = self.recording.load(Ordering::Relaxed);
        let record_rate = self.record_sample_rate.load(Ordering::Relaxed);
        let record_frames = self.record_frames.load(Ordering::Relaxed);
        let total_ms = if sample_rate == 0 {
            0
        } else {
            total as u64 * 1000 / sample_rate as u64
        };
        let pending_take = lock(&self.pending_take).as_ref().map(|take| {
            let start_ms = take.session.draft.start_ms;
            let duration_ms = take.session.draft.duration_ms;
            let review_end = start_ms.saturating_add(duration_ms);
            let (preview_start_ms, preview_end_ms) = if take.full_song {
                (0, total_ms.max(review_end))
            } else {
                (start_ms, review_end)
            };
            TakeSummary {
                start_ms,
                duration_ms,
                sample_rate: take.session.draft.sample_rate,
                preview_start_ms,
                preview_end_ms,
                score: take.score.clone(),
            }
        });
        let levels = lock(&self.levels).iter().copied().collect();
        let mic_pitch = f32::from_bits(self.mic_pitch_hz.load(Ordering::Relaxed));
        let mic_pitch_hz = (mic_pitch > 0.0).then_some(mic_pitch);
        let reference_pitch = f32::from_bits(self.reference_pitch_hz.load(Ordering::Relaxed));
        let reference_pitch_hz = (reference_pitch > 0.0).then_some(reference_pitch);
        let mic_available = self.mic_available.load(Ordering::Relaxed);

        PlayerSnapshot {
            transport: TransportSnapshot {
                status,
                playing: self.playing.load(Ordering::Relaxed),
                position_ms: if sample_rate == 0 {
                    0
                } else {
                    cursor as u64 * 1000 / sample_rate as u64
                },
                duration_ms: total_ms,
                sample_rate,
                output_device: lock(&self.output_device).clone(),
                load_serial: self.load_serial.load(Ordering::Relaxed),
                error: lock(&self.error).clone().map(EngineError::Load),
            },
            microphone: MicrophoneSnapshot {
                device: lock(&self.mic_device).clone(),
                available: mic_available,
                error: lock(&self.mic_error).clone().map(EngineError::Microphone),
                latency_ms: self.mic_latency_ms.load(Ordering::Relaxed),
                test_running: self.latency_test_running.load(Ordering::Relaxed),
                test_result_ms: {
                    let value = self.latency_test_result_ms.load(Ordering::Relaxed);
                    (value >= 0).then_some(value as u32)
                },
                test_error: lock(&self.latency_test_error)
                    .clone()
                    .map(EngineError::Latency),
                monitoring: self.mic_monitor.load(Ordering::Relaxed),
            },
            mix: MixSnapshot {
                gains: Gains {
                    microphone: f32::from_bits(self.mic_gain.load(Ordering::Relaxed)),
                    instrumental: f32::from_bits(self.instrumental_gain.load(Ordering::Relaxed)),
                    guide: f32::from_bits(self.guide_gain.load(Ordering::Relaxed)),
                },
                review_backing: f32::from_bits(self.review_backing_gain.load(Ordering::Relaxed)),
                review_vocal: f32::from_bits(self.review_vocal_gain.load(Ordering::Relaxed)),
                key_shift: self.key_shift.load(Ordering::Relaxed),
                levels,
            },
            take: TakeSnapshot {
                recording,
                recording_ms: if recording && record_rate > 0 {
                    record_frames as u64 * 1000 / record_rate as u64
                } else {
                    0
                },
                saving: self.saving_recording.load(Ordering::Relaxed),
                save_progress: self.save_progress.load(Ordering::Relaxed),
                save_stage: SaveStage::from_code(self.save_stage.load(Ordering::Relaxed)),
                pending: pending_take,
                previewing: self.previewing.load(Ordering::Relaxed),
                last: lock(&self.last_recording).clone(),
                error: lock(&self.recording_error)
                    .clone()
                    .map(EngineError::Recording),
            },
            pitch: PitchSnapshot {
                mic_hz: mic_pitch_hz,
                mic_position_ms: self.mic_pitch_position_ms.load(Ordering::Relaxed),
                mic_serial: self.mic_pitch_serial.load(Ordering::Relaxed),
                reference_hz: reference_pitch_hz,
                available: mic_available && status == PlayerStatus::Ready,
                reference_ready: self.reference_track_ready.load(Ordering::Relaxed),
                reference_generation: self.reference_track_generation.load(Ordering::Relaxed),
                reference_is_guide: self.pitch_reference_is_guide.load(Ordering::Relaxed),
            },
            score: lock(&self.score_snapshot).clone(),
        }
    }
}

impl Shared {
    /// Clears everything a fresh load must not keep from the previous song.
    /// Field-by-field equivalents of the original reset, same ordering.
    pub(crate) fn reset_for_load(&self) {
        self.status.store(STATUS_LOADING, Ordering::Release);
        self.playing.store(false, Ordering::Relaxed);
        self.cursor.store(0, Ordering::Relaxed);
        self.total_frames.store(0, Ordering::Relaxed);
        self.sample_rate.store(0, Ordering::Relaxed);
        self.mic_available.store(false, Ordering::Relaxed);
        self.recording.store(false, Ordering::Relaxed);
        self.saving_recording.store(false, Ordering::Relaxed);
        self.save_progress.store(0, Ordering::Relaxed);
        self.save_stage
            .store(SaveStage::Mixing.code(), Ordering::Relaxed);
        self.record_frames.store(0, Ordering::Relaxed);
        self.record_start_frame.store(0, Ordering::Relaxed);
        self.record_gate_frame.store(0, Ordering::Relaxed);
        self.record_sample_rate.store(0, Ordering::Relaxed);
        self.previewing.store(false, Ordering::Relaxed);
        self.review_backing_gain
            .store(1.0_f32.to_bits(), Ordering::Relaxed);
        self.review_vocal_gain
            .store(1.0_f32.to_bits(), Ordering::Relaxed);
        self.mic_sample_rate.store(0, Ordering::Relaxed);
        self.mic_pitch_hz.store(0, Ordering::Relaxed);
        self.reference_pitch_hz.store(0, Ordering::Relaxed);
        self.pitch_reference_is_guide
            .store(false, Ordering::Relaxed);
        lock(&self.record_buffer).clear();
        *lock(&self.pending_take) = None;
        *lock(&self.preview_source) = None;
        *lock(&self.last_recording) = None;
        *lock(&self.reference_onsets) = None;
        *lock(&self.score_plan) = None;
        *lock(&self.score_snapshot) = ScoreSnapshot::default();
        lock(&self.levels).clear();
        *lock(&self.error) = None;
        *lock(&self.recording_error) = None;
        *lock(&self.output_device) = String::new();
        *lock(&self.mic_device) = None;
        *lock(&self.mic_error) = None;
        cancel_latency_test(self);
        self.latency_test_result_ms.store(-1, Ordering::Relaxed);
        *lock(&self.latency_test_error) = None;
    }
}

impl Shared {
    /// Drops everything a released song leaves behind without allocating or
    /// taking a new lock: the transport goes idle and the frame range and
    /// analysis products can be freed. The preview source, score plan and score
    /// snapshot are derived from the released mix, so they go too. Recording
    /// and take state stay untouched: a release that would lose a take never
    /// calls this.
    pub(crate) fn mark_released(&self) {
        self.status.store(STATUS_IDLE, Ordering::Release);
        self.total_frames.store(0, Ordering::Relaxed);
        self.sample_rate.store(0, Ordering::Relaxed);
        self.cursor.store(0, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        self.previewing.store(false, Ordering::Relaxed);
        self.mic_available.store(false, Ordering::Relaxed);
        self.pitch_reference_is_guide
            .store(false, Ordering::Relaxed);
        self.reference_track_ready.store(false, Ordering::Relaxed);
        *lock(&self.reference_onsets) = None;
        // Normally already cleared with `pending_take`, but a broken invariant
        // must not let the dry vocal keep its ~46 MB alive.
        *lock(&self.preview_source) = None;
        *lock(&self.score_plan) = None;
        *lock(&self.score_snapshot) = ScoreSnapshot::default();
        lock(&self.levels).clear();
    }
}

impl Shared {
    /// Reports whether a worker's `generation` may still write save state.
    pub(crate) fn save_generation_current(&self, generation: u64) -> bool {
        self.save_generation.load(Ordering::Acquire) == generation
    }

    /// Cooperative cancellation check used by the save pipeline.
    pub(crate) fn save_cancelled(&self, generation: u64) -> bool {
        self.save_cancel.load(Ordering::Acquire) || !self.save_generation_current(generation)
    }

    /// Starts a new save epoch. The caller must have validated the take/mix and
    /// ensured no other save is running.
    pub(crate) fn begin_save(&self) -> u64 {
        let _guard = lock(&self.save_lock);
        self.save_cancel.store(false, Ordering::Release);
        let generation = self.save_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.saving_recording.store(true, Ordering::Release);
        self.save_progress.store(0, Ordering::Relaxed);
        self.save_stage
            .store(SaveStage::Mixing.code(), Ordering::Relaxed);
        generation
    }

    /// Cancels the active save and invalidates its generation. The worker stops
    /// at its next checkpoint and can no longer publish or clear take state.
    pub(crate) fn cancel_save(&self) {
        let _guard = lock(&self.save_lock);
        self.save_cancel.store(true, Ordering::Release);
        self.save_generation.fetch_add(1, Ordering::AcqRel);
        self.saving_recording.store(false, Ordering::Release);
    }

    /// Writes save progress only while `generation` is still the active save.
    pub(crate) fn set_save_progress(&self, generation: u64, value: u8) {
        if self.save_generation_current(generation) {
            self.save_progress.store(value, Ordering::Relaxed);
        }
    }

    /// Writes the save stage only while `generation` is still the active save.
    pub(crate) fn set_save_stage(&self, generation: u64, stage: SaveStage) {
        if self.save_generation_current(generation) {
            self.save_stage.store(stage.code(), Ordering::Relaxed);
        }
    }
}
