//! The `Player` facade, the command enum, and the control thread that owns the
//! CPAL streams. Commands are one-line projections onto `Command`; the thread
//! keeps its original timing, ordering, and lock behavior.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use kba_core::scoring::{
    SCORING_VERSION, ScorePlan, ScoreSummary, Scoreboard, grade_for_percentage_bp, percentage_bp,
};
use kba_core::{Gains, TakeDraft};

use crate::device::{
    DecodedStems, OutputTarget, Sink, build_mic_stream, build_sink, decode_stems,
    mic_selection_warning, output_target,
};
use crate::latency::{cancel_latency_test, poll_latency_test, start_latency_test};
use crate::pitch::{
    PitchState, invalidate_reference_track, spawn_reference_track, store_pitch, update_pitch,
};
use crate::recording::{PendingTake, TakeSession, compensate_latency};
use crate::rhythm::spawn_reference_onsets;
use crate::save;
use crate::state::{
    EngineError, PlayerSnapshot, ReferencePitchPoint, ReviewLoad, STATUS_READY, ScoreSnapshot,
    Shared, lock,
};
use crate::stem::decode_mono;
use crate::take_score::add_rhythm;

/// Handle used by the UI. Dropping it stops the audio thread.
pub struct Player {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    /// Set when the control thread can no longer receive commands. Control
    /// methods cannot report a failure through their return value any more, so
    /// the UI can check `is_alive` if it needs to distinguish a stopped engine.
    alive: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    pub fn new() -> Self {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let thread_shared = Arc::clone(&shared);

        let thread = std::thread::Builder::new()
            .name("kba-audio".to_string())
            .spawn(move || audio_thread(receiver, thread_shared))
            .expect("failed to spawn the audio thread");

        Self {
            commands,
            shared,
            alive: Arc::new(AtomicBool::new(true)),
            thread: Some(thread),
        }
    }

    /// Replaces the current stems. Decoding happens on the audio thread.
    pub fn load(&self, instrumental: PathBuf, vocals: Option<PathBuf>) -> Result<(), EngineError> {
        self.try_send(Command::Load {
            instrumental,
            vocals,
        })
    }

    pub fn play(&self) {
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    /// Stops playback and finishes an active take. An early stop keeps only
    /// the recorded range when saving.
    pub fn stop(&self) {
        self.send(Command::Stop { full_song: false });
    }

    /// Stops at the end of the song (skip outro / natural end) so the take is
    /// saved with the complete intro and outro.
    pub fn stop_full_song(&self) {
        self.send(Command::Stop { full_song: true });
    }

    /// Stops playback and drops the decoded stems, reference track and output
    /// stream when no take still needs them. A running recording, an active
    /// save or a take waiting for review only stops the transport; the audio
    /// thread then keeps the mix alive for the take.
    pub fn release(&self) {
        self.send(Command::Unload);
    }

    pub fn seek(&self, position_ms: u64) {
        self.send(Command::Seek(position_ms));
    }

    /// Restarts an active take at `position_ms`, discarding any samples recorded
    /// before it. "Skip intro" uses this while recording so the seek is not
    /// clamped to the old take start (which was the click moment).
    pub fn restart_take_from(&self, position_ms: u64) {
        self.send(Command::RestartTake(position_ms));
    }

    /// Resumes a paused take from a run-up position while only recording again
    /// from `record_from_ms`; earlier recorded audio is preserved.
    pub fn resume_recording(&self, pre_roll_ms: u64, record_from_ms: u64) {
        self.send(Command::ResumeRecording {
            pre_roll_ms,
            record_from_ms,
        });
    }

    pub fn replay_take(&self) {
        self.send(Command::PlayPreview);
    }

    pub fn set_gains(&self, gains: Gains) {
        self.send(Command::SetGains(gains));
    }

    /// Supplies the per-song line plan built from lyrics and the reference
    /// track. Calling this before a take starts resets the live scoreboard.
    pub fn set_score_plan(&self, plan: ScorePlan) {
        self.send(Command::SetScorePlan(plan));
    }

    /// Changes the live key in semitones; safe while playback is running.
    pub fn set_key_shift(&self, semitones: i32) {
        self.shared
            .key_shift
            .store(semitones.clamp(-12, 12), Ordering::Relaxed);
    }

    pub fn set_mic_monitor(&self, enabled: bool) {
        self.send(Command::SetMicMonitor(enabled));
    }

    /// Lists every host input device by its display name.
    pub fn input_devices() -> Vec<String> {
        let host = cpal::default_host();
        let mut names = Vec::new();
        if let Ok(devices) = host.input_devices() {
            for device in devices {
                if let Ok(description) = device.description() {
                    let name = description.name().to_string();
                    if !name.is_empty() && !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        names.sort();
        names
    }

    /// Selects a microphone by display name; `None` uses the system default.
    /// The running input stream is rebuilt on the audio thread.
    pub fn set_mic_device(&self, device: Option<String>) {
        self.send(Command::SetMicDevice(device));
    }

    /// Sets the round-trip latency compensation used for recording alignment
    /// and pitch scoring.
    pub fn set_input_latency_ms(&self, milliseconds: u32) {
        self.shared
            .mic_latency_ms
            .store(milliseconds.min(500), Ordering::Relaxed);
    }

    /// Plays a short calibration click and measures when it reaches the
    /// microphone. The result is exposed through the snapshot.
    pub fn start_latency_test(&self) {
        self.send(Command::StartLatencyTest);
    }

    /// Gains used when previewing and flattening a finished take.
    pub fn set_review_gains(&self, backing: f32, vocal: f32) {
        self.send(Command::SetReviewGains { backing, vocal });
    }

    /// Starts capturing the microphone into a new take and starts playback
    /// from the current playhead. Files are written under `directory`.
    pub fn start_recording(
        &self,
        directory: PathBuf,
        song_id: String,
        profile: String,
        title: String,
        artist: String,
    ) {
        self.send(Command::StartRecording {
            directory,
            song_id,
            profile,
            title,
            artist,
        });
    }

    pub fn stop_recording(&self) {
        self.send(Command::StopRecording);
    }

    /// Writes the take currently waiting for review.
    pub fn save_take(&self) {
        self.send(Command::SaveTake);
    }

    /// Throws the take currently waiting for review away.
    pub fn discard_take(&self) {
        self.send(Command::DiscardTake);
    }

    /// Loads a previously saved take (backing + dry vocal) for a new mix.
    pub fn load_review(&self, request: ReviewLoad) {
        self.send(Command::LoadReview(request));
    }

    /// Returns the whole-song reference pitch track once analysis finishes.
    pub fn reference_pitch_track(&self) -> Option<Arc<Vec<ReferencePitchPoint>>> {
        lock(&self.shared.reference_track).clone()
    }

    /// Latest successfully loaded track id; used by the UI to avoid starting
    /// playback against a stale snapshot while a new song is still loading.
    pub fn load_serial(&self) -> u64 {
        self.shared.load_serial.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared.snapshot()
    }

    /// False once the control thread can no longer receive commands. Control
    /// methods are fire-and-forget, so this is the only synchronous signal that
    /// the engine has stopped.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            self.alive.store(false, Ordering::Release);
        }
    }

    fn try_send(&self, command: Command) -> Result<(), EngineError> {
        match self.commands.send(command) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.alive.store(false, Ordering::Release);
                Err(EngineError::Engine("音频线程已停止".to_string()))
            }
        }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Wake a running save worker before the control thread waits on it.
        self.shared.cancel_save();
        self.alive.store(false, Ordering::Release);
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            // Let the audio thread shut down; any unsaved take is discarded.
            let _ = thread.join();
        }
    }
}

enum Command {
    Load {
        instrumental: PathBuf,
        vocals: Option<PathBuf>,
    },
    Play,
    Pause,
    Stop {
        full_song: bool,
    },
    Seek(u64),
    /// Rewinds a paused take to a run-up position and resumes recording from
    /// `record_from_ms`, keeping the earlier recorded samples intact.
    ResumeRecording {
        pre_roll_ms: u64,
        record_from_ms: u64,
    },
    /// Rebases an active take to `position_ms`, dropping earlier samples.
    RestartTake(u64),
    /// Restarts review playback at the take's own start.
    PlayPreview,
    SetGains(Gains),
    SetScorePlan(ScorePlan),
    SetMicMonitor(bool),
    SetMicDevice(Option<String>),
    StartLatencyTest,
    SetReviewGains {
        backing: f32,
        vocal: f32,
    },
    StartRecording {
        directory: PathBuf,
        song_id: String,
        profile: String,
        title: String,
        artist: String,
    },
    StopRecording,
    LoadReview(ReviewLoad),
    SaveTake,
    DiscardTake,
    /// Drops the loaded song and its output stream. Ignored while a take still
    /// needs the mix; see `release_blocked`.
    Unload,
    Shutdown,
}

struct RecordRequest {
    directory: PathBuf,
    song_id: String,
    profile: String,
    title: String,
    artist: String,
}

/// One decode job for the loading worker. Everything here is plain data; the
/// worker never touches CPAL, so stream creation stays on the control thread.
struct LoadJob {
    generation: u64,
    /// Output sample rate the stems must be resampled to.
    rate: u32,
    instrumental: PathBuf,
    vocals: Option<PathBuf>,
    /// Dry vocal decoded as mono for a review load.
    review_vocal: Option<PathBuf>,
}

/// The paths and optional review metadata for one load, grouped so `begin_load`
/// keeps a small signature.
struct LoadRequest {
    instrumental: PathBuf,
    vocals: Option<PathBuf>,
    review: Option<ReviewLoad>,
}

struct LoadResult {
    generation: u64,
    decoded: Result<DecodedLoad, String>,
}

struct DecodedLoad {
    stems: DecodedStems,
    /// Dry mono vocal for a review load.
    dry_vocal: Option<Vec<f32>>,
}

/// The load currently being decoded, plus what the control thread needs to
/// finish it: the device target, the reference generation, and review metadata.
struct ActiveLoad {
    generation: u64,
    track_generation: u64,
    review: Option<ReviewLoad>,
    target: OutputTarget,
}

fn audio_thread(receiver: Receiver<Command>, shared: Arc<Shared>) {
    let mut sink: Option<Sink> = None;
    let mut record_session: Option<TakeSession> = None;
    let mut pitch_state = PitchState::default();
    let mut score_board: Option<Scoreboard> = None;
    let mut last_score_publish = Instant::now();
    let mut score_dirty = true;
    let mut latency_test_started: Option<Instant> = None;
    let mut save_worker: Option<std::thread::JoinHandle<()>> = None;

    // Decoding and resampling run on a dedicated worker; the control thread
    // only builds the CPAL streams once the decoded stems arrive.
    let (load_jobs, load_job_receiver) = mpsc::channel::<LoadJob>();
    let (load_result_sender, load_results) = mpsc::channel::<LoadResult>();
    let latest_load_generation = Arc::new(AtomicU64::new(0));
    let load_worker = {
        let latest = Arc::clone(&latest_load_generation);
        std::thread::Builder::new()
            .name("kba-audio-load".to_string())
            .spawn(move || load_worker_loop(load_job_receiver, load_result_sender, latest))
            .expect("failed to spawn the load worker")
    };
    let mut active_load: Option<ActiveLoad> = None;
    // A Play that arrives while the async load is still decoding must be
    // applied once the sink exists. The old blocking load naturally ordered it
    // after the stream was built; dropping it left the work loaded but silent
    // until the user pressed play a second time.
    let mut play_when_ready = false;

    loop {
        // Pitch is sampled on this tick; keeping it short makes the graph
        // track note changes without the old ~100 ms stepping.
        let command = match receiver.recv_timeout(Duration::from_millis(40)) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        match command {
            Some(Command::Load {
                instrumental,
                vocals,
            }) => {
                play_when_ready = false;
                let track_generation = prepare_load(
                    &shared,
                    &mut sink,
                    &mut record_session,
                    &mut latency_test_started,
                    &mut pitch_state,
                );
                score_board = None;
                begin_load(
                    &shared,
                    &mut active_load,
                    &load_jobs,
                    &latest_load_generation,
                    track_generation,
                    LoadRequest {
                        instrumental,
                        vocals,
                        review: None,
                    },
                );
            }
            Some(Command::LoadReview(request)) => {
                play_when_ready = false;
                let track_generation = prepare_load(
                    &shared,
                    &mut sink,
                    &mut record_session,
                    &mut latency_test_started,
                    &mut pitch_state,
                );
                score_board = None;
                let review = request.clone();
                begin_load(
                    &shared,
                    &mut active_load,
                    &load_jobs,
                    &latest_load_generation,
                    track_generation,
                    LoadRequest {
                        instrumental: request.instrumental,
                        vocals: request.vocals,
                        review: Some(review),
                    },
                );
            }
            Some(Command::Play) => {
                if should_wait_for_load(sink.is_some(), active_load.is_some()) {
                    // The song is still decoding on the load worker. Remember
                    // the intent; the result handler starts playback once the
                    // sink exists.
                    play_when_ready = true;
                } else if let Some(preview) = lock(&shared.preview_source).clone() {
                    let end = preview.end_frame;
                    let cursor = shared.cursor.load(Ordering::Relaxed);
                    if cursor < preview.play_start_frame || cursor >= end {
                        shared
                            .cursor
                            .store(preview.play_start_frame, Ordering::Relaxed);
                    }
                    shared.previewing.store(true, Ordering::Relaxed);
                    if play_starts_transport(sink.is_some()) {
                        shared.playing.store(true, Ordering::Relaxed);
                    }
                } else {
                    let total = shared.total_frames.load(Ordering::Relaxed);
                    if total > 0 && shared.cursor.load(Ordering::Relaxed) >= total {
                        shared.cursor.store(0, Ordering::Relaxed);
                    }
                    if play_starts_transport(sink.is_some()) {
                        shared.playing.store(true, Ordering::Relaxed);
                    }
                }
            }
            Some(Command::Pause) => {
                // Keep the take open: resuming continues the same WAV.
                play_when_ready = false;
                shared.playing.store(false, Ordering::Relaxed);
            }
            Some(Command::Stop { full_song }) => {
                play_when_ready = false;
                finish_recording(
                    &shared,
                    record_session.take(),
                    full_song,
                    true,
                    score_board.as_mut(),
                );
                shared.playing.store(false, Ordering::Relaxed);
            }
            Some(Command::ResumeRecording {
                pre_roll_ms,
                record_from_ms,
            }) => {
                if record_session.is_some() {
                    let rate = shared.sample_rate.load(Ordering::Relaxed) as u64;
                    let vocal_rate = shared.mic_sample_rate.load(Ordering::Relaxed).max(1);
                    if rate > 0 {
                        let total = shared.total_frames.load(Ordering::Relaxed);
                        let start = shared.record_start_frame.load(Ordering::Relaxed);
                        let gate = ((record_from_ms * rate / 1000) as usize)
                            .max(start)
                            .min(total);
                        let pre_roll = ((pre_roll_ms * rate / 1000) as usize).max(start).min(gate);
                        // The buffer is at the native capture rate; convert the
                        // output-frame span before truncating it.
                        let relative = gate.saturating_sub(start);
                        let relative_native = native_frames(relative, rate as u32, vocal_rate);
                        {
                            let mut buffer = lock(&shared.record_buffer);
                            debug_assert!(
                                buffer.capacity()
                                    >= native_frames(
                                        total.saturating_sub(start),
                                        rate as u32,
                                        vocal_rate
                                    ),
                                "recording buffer lost its preallocated take capacity"
                            );
                            buffer.resize(relative_native, 0.0);
                        }
                        shared
                            .record_frames
                            .store(relative_native, Ordering::Relaxed);
                        shared.record_gate_frame.store(gate, Ordering::Relaxed);
                        shared.record_start_frame.store(start, Ordering::Relaxed);
                        shared
                            .record_sample_rate
                            .store(vocal_rate, Ordering::Relaxed);
                        shared.recording.store(true, Ordering::SeqCst);
                        shared.cursor.store(pre_roll, Ordering::Relaxed);
                        shared.playing.store(true, Ordering::Relaxed);
                        shared
                            .mic_pitch_position_ms
                            .store(pre_roll as u64 * 1000 / rate, Ordering::Relaxed);
                        pitch_state.reset(&shared);
                        if let Some(board) = score_board.as_mut() {
                            board.resume_at_position(record_from_ms);
                            publish_score(&shared, Some(board));
                        }
                    }
                }
            }
            Some(Command::RestartTake(position_ms)) => {
                if let Some(session) = record_session.as_mut() {
                    let rate = shared.sample_rate.load(Ordering::Relaxed) as u64;
                    let vocal_rate = shared.mic_sample_rate.load(Ordering::Relaxed).max(1);
                    if rate > 0 {
                        let total = shared.total_frames.load(Ordering::Relaxed);
                        let target = ((position_ms * rate / 1000) as usize).min(total);
                        let target_native = native_frames(target, rate as u32, vocal_rate);
                        if let Some(sink) = sink.as_ref()
                            && let Ok(mut mic) = sink.mic.lock()
                        {
                            mic.prefill_silence();
                        }
                        {
                            let mut buffer = lock(&shared.record_buffer);
                            buffer.clear();
                            let native_total = native_frames(total, rate as u32, vocal_rate);
                            let needed = native_total.saturating_sub(buffer.capacity());
                            if needed > 0 {
                                buffer.reserve_exact(needed);
                            }
                            // Keep the song's intro: rebase the take to 0 with
                            // silence up to the skip target. The backing is
                            // played from 0 by the preview/save mix, so the
                            // replay keeps its intro instead of starting at the
                            // skip point.
                            buffer.resize(target_native, 0.0);
                        }
                        shared.record_frames.store(target_native, Ordering::Relaxed);
                        shared.record_start_frame.store(0, Ordering::Relaxed);
                        shared.record_gate_frame.store(target, Ordering::Relaxed);
                        shared
                            .record_sample_rate
                            .store(vocal_rate, Ordering::Relaxed);
                        session.draft.start_ms = 0;
                        shared.recording.store(true, Ordering::SeqCst);
                        shared.cursor.store(target, Ordering::Relaxed);
                        shared.playing.store(true, Ordering::Relaxed);
                        shared
                            .mic_pitch_position_ms
                            .store(target as u64 * 1000 / rate, Ordering::Relaxed);
                        pitch_state.reset(&shared);
                        score_board = lock(&shared.score_plan).clone().map(Scoreboard::new);
                        publish_score(&shared, score_board.as_ref());
                    }
                }
            }
            Some(Command::PlayPreview) => {
                let preview = lock(&shared.preview_source).clone();
                if let Some(preview) = preview {
                    shared
                        .cursor
                        .store(preview.play_start_frame, Ordering::Relaxed);
                    shared.previewing.store(true, Ordering::Relaxed);
                    if play_starts_transport(sink.is_some()) {
                        shared.playing.store(true, Ordering::Relaxed);
                    }
                }
            }
            Some(Command::Seek(position_ms)) => {
                let rate = shared.sample_rate.load(Ordering::Relaxed) as u64;
                let total = shared.total_frames.load(Ordering::Relaxed);
                if rate > 0 {
                    let frame = (position_ms * rate / 1000) as usize;
                    let start_frame = shared.record_start_frame.load(Ordering::Relaxed);
                    let preview = lock(&shared.preview_source).clone();
                    let target = if let Some(preview) = preview.as_ref() {
                        // Review playback is limited to the saved/reviewed
                        // range: the whole song for a normal finish, only the
                        // performed part for an early finish.
                        let end = preview.end_frame.min(total);
                        frame.clamp(preview.play_start_frame.min(end), end)
                    } else if record_session.is_some() {
                        // Never seek before the take's start: the WAV has no
                        // samples for earlier song time.
                        frame.max(start_frame).min(total)
                    } else {
                        frame.min(total)
                    };

                    if record_session.is_some() {
                        let relative = target.saturating_sub(start_frame);
                        let vocal_rate = shared.mic_sample_rate.load(Ordering::Relaxed).max(1);
                        let relative_native = native_frames(relative, rate as u32, vocal_rate);
                        {
                            let mut buffer = lock(&shared.record_buffer);
                            // Every seek target is clamped to `total`, which
                            // is exactly the range `begin_recording` reserved,
                            // so a seek never grows the buffer past it.
                            debug_assert!(
                                buffer.capacity()
                                    >= native_frames(
                                        total.saturating_sub(start_frame),
                                        rate as u32,
                                        vocal_rate
                                    ),
                                "recording buffer lost its preallocated take capacity"
                            );
                            buffer.resize(relative_native, 0.0);
                        }
                        shared
                            .record_frames
                            .store(relative_native, Ordering::Relaxed);
                        // A manual seek records from the new position; clear
                        // any pending resume gate.
                        shared.record_gate_frame.store(target, Ordering::Relaxed);
                    }
                    if preview.is_some() {
                        shared.previewing.store(true, Ordering::Relaxed);
                    }

                    let was_playing = shared.playing.swap(false, Ordering::Relaxed);
                    shared.cursor.store(target, Ordering::Relaxed);
                    shared
                        .mic_pitch_position_ms
                        .store(target as u64 * 1000 / rate, Ordering::Relaxed);
                    shared.playing.store(was_playing, Ordering::Relaxed);
                    if !shared.previewing.load(Ordering::Relaxed) {
                        pitch_state.reset(&shared);
                        if let Some(board) = score_board.as_mut() {
                            board.seek(target as u64 * 1000 / rate);
                            publish_score(&shared, Some(board));
                        }
                    }
                }
            }
            Some(Command::SetGains(gains)) => {
                shared.instrumental_gain.store(
                    gains.instrumental.clamp(0.0, 2.0).to_bits(),
                    Ordering::Relaxed,
                );
                shared
                    .guide_gain
                    .store(gains.guide.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
                shared.mic_gain.store(
                    gains.microphone.clamp(0.0, 3.0).to_bits(),
                    Ordering::Relaxed,
                );
            }
            Some(Command::SetScorePlan(plan)) => {
                if record_session.is_some() {
                    if score_board.is_none() {
                        *lock(&shared.score_plan) = Some(plan.clone());
                        score_board = Some(Scoreboard::new(plan));
                    }
                } else {
                    *lock(&shared.score_plan) = Some(plan.clone());
                    score_board = Some(Scoreboard::new(plan));
                }
                publish_score(&shared, score_board.as_ref());
            }
            Some(Command::SetMicMonitor(enabled)) => {
                shared.mic_monitor.store(enabled, Ordering::Relaxed);
            }
            Some(Command::SetMicDevice(device)) => {
                *lock(&shared.preferred_mic) = device.clone();
                *lock(&shared.mic_error) = None;
                if let Some(sink) = sink.as_mut() {
                    if shared.recording.load(Ordering::Relaxed) {
                        *lock(&shared.mic_error) = Some("录音中不能切换麦克风".to_string());
                    } else {
                        // Drop the old stream before opening the new device so
                        // exclusive-mode drivers release it first.
                        sink._input = None;
                        lock(&sink.mic).clear();
                        shared.mic_available.store(false, Ordering::Relaxed);
                        let rate = shared.sample_rate.load(Ordering::Relaxed);
                        match build_mic_stream(
                            &shared,
                            Arc::clone(&sink.mic),
                            rate,
                            device.as_deref(),
                        ) {
                            Ok((stream, name)) => {
                                sink._input = Some(stream);
                                *lock(&shared.mic_device) = name.clone();
                                *lock(&shared.mic_error) =
                                    mic_selection_warning(device.as_deref(), name.as_deref());
                                shared.mic_available.store(true, Ordering::Relaxed);
                            }
                            Err(error) => {
                                *lock(&shared.mic_device) = None;
                                *lock(&shared.mic_error) = Some(error);
                            }
                        }
                    }
                }
            }
            Some(Command::StartLatencyTest) => match start_latency_test(&shared) {
                Ok(()) => latency_test_started = Some(Instant::now()),
                Err(error) => *lock(&shared.latency_test_error) = Some(error),
            },
            Some(Command::SetReviewGains { backing, vocal }) => {
                shared
                    .review_backing_gain
                    .store(backing.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
                shared
                    .review_vocal_gain
                    .store(vocal.clamp(0.0, 3.0).to_bits(), Ordering::Relaxed);
            }
            Some(Command::StartRecording {
                directory,
                song_id,
                profile,
                title,
                artist,
            }) => {
                play_when_ready = false;
                if record_session.is_none() {
                    if let Some(sink) = sink.as_ref()
                        && let Ok(mut mic) = sink.mic.lock()
                    {
                        mic.prefill_silence();
                    }
                    pitch_state.reset(&shared);
                    score_board = lock(&shared.score_plan).clone().map(Scoreboard::new);
                    publish_score(&shared, score_board.as_ref());
                    match begin_recording(
                        &shared,
                        sink.is_some(),
                        RecordRequest {
                            directory,
                            song_id,
                            profile,
                            title,
                            artist,
                        },
                    ) {
                        Ok(session) => record_session = Some(session),
                        Err(error) => *lock(&shared.recording_error) = Some(error),
                    }
                }
            }
            Some(Command::StopRecording) => {
                shared.playing.store(false, Ordering::Relaxed);
                finish_recording(
                    &shared,
                    record_session.take(),
                    false,
                    true,
                    score_board.as_mut(),
                );
            }
            Some(Command::SaveTake) => {
                shared.playing.store(false, Ordering::Relaxed);
                if let Err(error) = save::spawn_save(
                    &shared,
                    sink.as_ref().map(|sink| Arc::clone(&sink._mix)),
                    &mut save_worker,
                ) {
                    *lock(&shared.recording_error) = Some(error);
                }
            }
            Some(Command::DiscardTake) => {
                shared.playing.store(false, Ordering::Relaxed);
                shared.cancel_save();
                discard_pending(&shared);
                pitch_state.reset(&shared);
                score_board = lock(&shared.score_plan).clone().map(Scoreboard::new);
                publish_score(&shared, score_board.as_ref());
            }
            Some(Command::Unload) => {
                play_when_ready = false;
                let pending_take = lock(&shared.pending_take).is_some();
                if release_blocked(
                    shared.recording.load(Ordering::Acquire),
                    shared.saving_recording.load(Ordering::Acquire),
                    pending_take,
                ) {
                    // A take still owns the mix: stop the transport but keep
                    // the stems, reference track and streams alive.
                    shared.playing.store(false, Ordering::Relaxed);
                } else {
                    // Forget the load the control thread is waiting for and
                    // advance the generation so a result already decoding is
                    // dropped instead of rebuilding the sink.
                    invalidate_active_load(&mut active_load, &latest_load_generation);
                    dispose_output(
                        &shared,
                        &mut sink,
                        &mut latency_test_started,
                        &mut pitch_state,
                        Shared::mark_released,
                    );
                    // The old plan/scoreboard describe the released song; a
                    // later load installs its own plan.
                    score_board = None;
                }
            }
            Some(Command::Shutdown) => {
                shared.cancel_save();
                if let Some(worker) = save_worker.take() {
                    let _ = worker.join();
                }
                finish_recording(&shared, record_session.take(), true, false, None);
                discard_pending(&shared);
                cancel_latency_test(&shared);
                invalidate_reference_track(&shared);
                break;
            }
            None => {
                // Only the natural end of the song closes the take; pausing
                // mid-song keeps it open so resuming continues the same WAV.
                let total = shared.total_frames.load(Ordering::Relaxed);
                let cursor = shared.cursor.load(Ordering::Relaxed);
                if shared.recording.load(Ordering::Relaxed)
                    && !shared.playing.load(Ordering::Relaxed)
                    && total > 0
                    && cursor >= total
                    && let Some(session) = record_session.take()
                {
                    finish_recording(&shared, Some(session), true, true, score_board.as_mut());
                }
            }
        }

        // Never block on decoding: apply any finished load that is still the
        // one the user is waiting for, and drop results from a superseded load.
        while let Ok(result) = load_results.try_recv() {
            if result_is_current(
                active_load.as_ref().map(|load| load.generation),
                result.generation,
            ) {
                let pending = active_load.take().expect("generation matched active load");
                let applied = apply_load(&shared, &mut sink, pending, result);
                if applied && play_when_ready {
                    shared.playing.store(true, Ordering::Relaxed);
                }
                play_when_ready = false;
            }
        }

        poll_latency_test(&shared, &mut latency_test_started);

        if let Some(sink) = sink.as_ref() {
            if let Some(sample) = update_pitch(&shared, &sink._mix, &sink.mic, &mut pitch_state)
                && let Some(board) = score_board.as_mut()
            {
                board.observe(sample);
                let committed = board.take_last_committed().is_some();
                if committed
                    || score_dirty
                    || last_score_publish.elapsed() >= Duration::from_millis(200)
                {
                    publish_score(&shared, Some(board));
                    last_score_publish = Instant::now();
                    score_dirty = false;
                }
            }
        } else {
            store_pitch(&shared.mic_pitch_hz, None);
            store_pitch(&shared.reference_pitch_hz, None);
        }
    }

    // Closing the job channel ends the loading worker's receive loop.
    drop(load_jobs);
    let _ = load_worker.join();
}

/// Common transition into a load: stop recording/saving/latency work, drop the
/// old stream, and reset the shared state. Returns the reference generation the
/// new track must publish under.
fn prepare_load(
    shared: &Shared,
    sink: &mut Option<Sink>,
    record_session: &mut Option<TakeSession>,
    latency_test_started: &mut Option<Instant>,
    pitch_state: &mut PitchState,
) -> u64 {
    shared.cancel_save();
    finish_recording(shared, record_session.take(), true, false, None);
    discard_pending(shared);
    dispose_output(
        shared,
        sink,
        latency_test_started,
        pitch_state,
        Shared::reset_for_load,
    )
}

/// The single teardown path for loaded output: drop the CPAL streams, cancel
/// latency/pitch work, invalidate the reference track and reset the shared
/// transport through `reset`. A new load and an explicit release only differ in
/// which state reset runs. Returns the reference generation the old track was
/// invalidated under.
fn dispose_output(
    shared: &Shared,
    sink: &mut Option<Sink>,
    latency_test_started: &mut Option<Instant>,
    pitch_state: &mut PitchState,
    reset: fn(&Shared),
) -> u64 {
    cancel_latency_test(shared);
    *latency_test_started = None;
    *sink = None;
    let track_generation = invalidate_reference_track(shared);
    reset(shared);
    pitch_state.reset(shared);
    track_generation
}

/// A release must not tear down a mix a take still needs: a running recording,
/// an in-flight save, or a take waiting for review. Such a request only stops
/// the transport.
fn release_blocked(recording: bool, saving_recording: bool, pending_take: bool) -> bool {
    recording || saving_recording || pending_take
}

/// Forgets the load the control thread is waiting for and advances the decode
/// generation, so a result already in flight is dropped instead of building a
/// sink for a song that was released or replaced.
fn invalidate_active_load<T>(active_load: &mut Option<T>, latest_generation: &AtomicU64) {
    *active_load = None;
    latest_generation.fetch_add(1, Ordering::AcqRel);
}

/// Starts decoding on the loading worker. Only the pure stem work is handed
/// off; the output device (and later the CPAL streams) stay on this thread.
fn begin_load(
    shared: &Shared,
    active_load: &mut Option<ActiveLoad>,
    jobs: &Sender<LoadJob>,
    latest_generation: &AtomicU64,
    track_generation: u64,
    request: LoadRequest,
) {
    // Invalidate any result still in flight, even when the new target cannot
    // be resolved below; the new job owns the generation it just advanced to.
    invalidate_active_load(active_load, latest_generation);
    let generation = latest_generation.load(Ordering::Acquire);

    let target = match output_target() {
        Ok(target) => target,
        Err(error) => {
            set_load_error(shared, error);
            return;
        }
    };
    let review = request.review;
    let job = LoadJob {
        generation,
        rate: target.rate(),
        instrumental: request.instrumental,
        vocals: request.vocals,
        review_vocal: review.as_ref().map(|request| request.vocal_path.clone()),
    };
    *active_load = Some(ActiveLoad {
        generation,
        track_generation,
        review,
        target,
    });
    if jobs.send(job).is_err() {
        set_load_error(shared, "音频加载线程已停止".to_string());
        *active_load = None;
    }
}

fn set_load_error(shared: &Shared, error: String) {
    *lock(&shared.error) = Some(error);
    shared
        .status
        .store(crate::state::STATUS_ERROR, Ordering::Release);
}

/// Builds the sink for a finished decode. Runs on the control thread because it
/// creates the CPAL streams.
fn apply_load(
    shared: &Arc<Shared>,
    sink: &mut Option<Sink>,
    pending: ActiveLoad,
    result: LoadResult,
) -> bool {
    let decoded = match result.decoded {
        Ok(decoded) => decoded,
        Err(error) => {
            set_load_error(shared, error);
            return false;
        }
    };
    let loaded = match build_sink(shared, pending.target, decoded.stems) {
        Ok(loaded) => loaded,
        Err(error) => {
            set_load_error(shared, error);
            return false;
        }
    };
    let rate = shared.sample_rate.load(Ordering::Relaxed);
    shared
        .pitch_reference_is_guide
        .store(loaded._mix.guide.is_some(), Ordering::Relaxed);
    // Remix also needs the whole-song reference track so the guide pitch
    // appears ahead of the playhead just like on the singing page.
    spawn_reference_track(
        Arc::clone(shared),
        Arc::clone(&loaded._mix),
        rate,
        pending.track_generation,
    );
    spawn_reference_onsets(
        Arc::clone(shared),
        Arc::clone(&loaded._mix),
        rate,
        pending.track_generation,
    );

    let Some(request) = pending.review else {
        shared.load_serial.fetch_add(1, Ordering::Relaxed);
        shared.status.store(STATUS_READY, Ordering::Release);
        *sink = Some(loaded);
        return true;
    };

    let Some(dry) = decoded.dry_vocal else {
        // The worker already rejects an empty dry vocal before returning.
        set_load_error(shared, "作品里的干声是空的".to_string());
        return false;
    };

    let start_frame = (request.start_ms * rate as u64 / 1000) as usize;
    let duration_ms = dry.len() as u64 * 1000 / rate.max(1) as u64;
    let samples = Arc::new(dry);
    let vocal_frames = samples.len();
    let summary = Arc::new(if request.max_points > 0 {
        ScoreSummary {
            points: request.points,
            max_points: request.max_points,
            percentage_bp: percentage_bp(request.points, request.max_points),
            grade: grade_for_percentage_bp(percentage_bp(request.points, request.max_points)),
            lines: Vec::new(),
        }
    } else {
        ScoreSummary::unscored()
    });
    *lock(&shared.pending_take) = Some(Arc::new(PendingTake {
        samples: Arc::clone(&samples),
        session: TakeSession {
            directory: request.directory,
            draft: TakeDraft {
                song_id: request.song_id,
                profile: request.profile,
                title: request.title,
                artist: request.artist,
                start_ms: request.start_ms,
                duration_ms,
                sample_rate: rate,
                points: request.points,
                max_points: request.max_points,
                scoring_version: request.scoring_version,
                key_shift: request.key_shift,
                created_unix_ms: 0,
            },
        },
        start_frame,
        // Preserve the range this saved take already has; full-song works use
        // start 0 and a full-length vocal, older ones stay trimmed.
        full_song: false,
        score: Arc::clone(&summary),
    }));
    *lock(&shared.score_snapshot) = ScoreSnapshot {
        ready: summary.max_points > 0,
        summary,
    };
    let total = shared.total_frames.load(Ordering::Relaxed);
    *lock(&shared.preview_source) = Some(Arc::new(crate::state::PreviewSource {
        vocal: samples,
        start_frame,
        play_start_frame: start_frame,
        end_frame: (start_frame + vocal_frames).min(total),
        key_shift: request.key_shift,
    }));
    shared.load_serial.fetch_add(1, Ordering::Relaxed);
    shared.status.store(STATUS_READY, Ordering::Release);
    shared.previewing.store(true, Ordering::Relaxed);
    shared.cursor.store(start_frame, Ordering::Relaxed);
    shared.playing.store(false, Ordering::Relaxed);
    *sink = Some(loaded);
    true
}

/// A worker result may only be applied while its generation is still the load
/// the control thread is waiting for. Results from a superseded load (quick
/// song switching) are dropped.
fn result_is_current(active_generation: Option<u64>, result_generation: u64) -> bool {
    active_generation == Some(result_generation)
}

fn publish_score(shared: &Shared, board: Option<&Scoreboard>) {
    let summary = board.map(Scoreboard::summary).unwrap_or_default();
    *lock(&shared.score_snapshot) = ScoreSnapshot {
        ready: board.is_some(),
        summary: Arc::new(summary),
    };
}

/// A Play that lands while the asynchronous load is still decoding must wait
/// for the sink. Without the deferral the command is dropped and the work
/// loads silently until the user presses play a second time.
fn should_wait_for_load(sink_ready: bool, load_active: bool) -> bool {
    !sink_ready && load_active
}

/// Play only starts the transport when a sink exists. After `Unload` the sink
/// is gone, so the command does not leave a released song marked as playing or
/// buffered as `play_when_ready`.
fn play_starts_transport(sink_ready: bool) -> bool {
    sink_ready
}

/// Dedicated decode worker: receives jobs, decodes and resamples pure data, and
/// sends the result back. It never creates a CPAL stream.
fn load_worker_loop(
    jobs: Receiver<LoadJob>,
    results: Sender<LoadResult>,
    latest_generation: Arc<AtomicU64>,
) {
    while let Ok(job) = jobs.recv() {
        // A newer load queued behind this one makes it obsolete before it
        // starts; skip the decode instead of delaying the new song.
        if job.generation != latest_generation.load(Ordering::Acquire) {
            continue;
        }
        let decoded = decode_load_job(&job);
        // If another load started while decoding, drop the result here too.
        // The control thread applies the same generation check.
        if job.generation != latest_generation.load(Ordering::Acquire) {
            continue;
        }
        if results
            .send(LoadResult {
                generation: job.generation,
                decoded,
            })
            .is_err()
        {
            break;
        }
    }
}

fn decode_load_job(job: &LoadJob) -> Result<DecodedLoad, String> {
    let stems = decode_stems(&job.instrumental, job.vocals.as_deref(), job.rate)?;
    let dry_vocal = match job.review_vocal.as_deref() {
        Some(path) => {
            let dry = decode_mono(path, job.rate)?;
            if dry.is_empty() {
                return Err("作品里的干声是空的".to_string());
            }
            Some(dry)
        }
        None => None,
    };
    Ok(DecodedLoad { stems, dry_vocal })
}

/// Frames the capture buffer may still receive after a take starts at
/// `cursor`. The output callback pushes one sample per played frame from the
/// record gate to the end of the song, and pause/seek/resume only truncate or
/// refill between `record_start_frame` and `total_frames`, so `total - start`
/// is the take's high-water mark.
fn record_frames_needed(total_frames: usize, cursor: usize) -> usize {
    total_frames.saturating_sub(cursor)
}

/// Headroom on top of the exact take length, so a stale cursor read on the
/// audio thread cannot force the `Vec` to grow inside the callback.
const RECORD_BUFFER_HEADROOM_FRAMES: usize = 4_096;

/// Converts an output-rate frame count to the native capture-rate count.
fn native_frames(output_frames: usize, output_rate: u32, vocal_rate: u32) -> usize {
    if output_rate == 0 {
        output_frames
    } else {
        (output_frames as u64 * vocal_rate as u64 / output_rate as u64) as usize
    }
}

fn record_buffer_reserve_frames(
    total_frames: usize,
    cursor: usize,
    output_rate: u32,
    vocal_rate: u32,
) -> usize {
    let output_frames = record_frames_needed(total_frames, cursor);
    native_frames(output_frames, output_rate, vocal_rate)
        .saturating_add(RECORD_BUFFER_HEADROOM_FRAMES)
}

fn begin_recording(
    shared: &Shared,
    sink_ready: bool,
    request: RecordRequest,
) -> Result<TakeSession, String> {
    if !sink_ready || shared.status.load(Ordering::Acquire) != STATUS_READY {
        return Err("音频还没有就绪".to_string());
    }
    if !shared.mic_available.load(Ordering::Relaxed) {
        return Err("没有可用的麦克风".to_string());
    }
    if shared.latency_test_running.load(Ordering::Relaxed) {
        return Err("延迟测试中不能开始录音".to_string());
    }
    if shared.saving_recording.load(Ordering::Acquire) {
        return Err("正在保存录音，请稍候再开始新的录音".to_string());
    }
    let play_rate = shared.sample_rate.load(Ordering::Relaxed).max(1);
    let vocal_rate = shared.mic_sample_rate.load(Ordering::Relaxed).max(1);

    let total = shared.total_frames.load(Ordering::Relaxed);
    let mut cursor = shared.cursor.load(Ordering::Relaxed);
    if total > 0 && cursor >= total {
        cursor = 0;
        shared.cursor.store(0, Ordering::Relaxed);
    }
    let start_ms = cursor as u64 * 1000 / play_rate as u64;

    // Reserve the whole take up front: the input callback appends native-rate
    // samples, so the buffer size follows the device rate rather than the
    // output rate.
    {
        let mut buffer = lock(&shared.record_buffer);
        buffer.clear();
        buffer.reserve_exact(record_buffer_reserve_frames(
            total, cursor, play_rate, vocal_rate,
        ));
    }
    shared.record_frames.store(0, Ordering::Relaxed);
    shared.record_start_frame.store(cursor, Ordering::Relaxed);
    shared.record_gate_frame.store(cursor, Ordering::Relaxed);
    // Record at the device's native rate; the dry vocal is resampled once to
    // the output rate when the take finishes, off the real-time path.
    shared
        .record_sample_rate
        .store(vocal_rate, Ordering::Relaxed);
    *lock(&shared.last_recording) = None;
    *lock(&shared.recording_error) = None;
    shared.recording.store(true, Ordering::SeqCst);
    shared.playing.store(true, Ordering::Relaxed);

    Ok(TakeSession {
        directory: request.directory,
        draft: TakeDraft {
            song_id: request.song_id,
            profile: request.profile,
            title: request.title,
            artist: request.artist,
            start_ms,
            // Filled by `finish_recording` once the samples exist.
            duration_ms: 0,
            sample_rate: play_rate,
            points: 0,
            max_points: 0,
            scoring_version: 0,
            key_shift: shared.key_shift.load(Ordering::Relaxed),
            created_unix_ms: 0,
        },
    })
}

/// Stops the capture and parks it for review. Nothing is written until the
/// user presses Save; leaving the stage or exiting discards it.
fn finish_recording(
    shared: &Shared,
    session: Option<TakeSession>,
    full_song: bool,
    compute_score: bool,
    score_board: Option<&mut Scoreboard>,
) {
    if !shared.recording.swap(false, Ordering::SeqCst) {
        return;
    }
    shared.record_frames.store(0, Ordering::Relaxed);
    shared.record_gate_frame.store(0, Ordering::Relaxed);

    let samples = std::mem::take(&mut *lock(&shared.record_buffer));
    let Some(mut session) = session else {
        *lock(&shared.recording_error) = Some("录音元数据丢失".to_string());
        return;
    };
    if samples.is_empty() {
        *lock(&shared.recording_error) = Some("没有录到麦克风声音".to_string());
        return;
    }

    let mix_rate = session.draft.sample_rate;
    let vocal_rate = shared.record_sample_rate.load(Ordering::Relaxed).max(1);
    let key_shift = session.draft.key_shift;
    let start_frame = shared.record_start_frame.load(Ordering::Relaxed);
    let latency_frames =
        (vocal_rate as u64 * shared.mic_latency_ms.load(Ordering::Relaxed) as u64 / 1000) as usize;
    let duration_ms = samples.len() as u64 * 1000 / vocal_rate.max(1) as u64;
    let total_frames = shared.total_frames.load(Ordering::Relaxed);
    let samples = compensate_latency(samples, latency_frames);
    // The take was captured at the device's native rate; resample once to the
    // song/mix rate here, never in the input callback.
    let samples = if vocal_rate == mix_rate {
        samples
    } else {
        crate::device::resample_mono_bandlimited(&samples, vocal_rate, mix_rate)
    };
    let recorded_frames = samples.len();
    let samples = Arc::new(samples);

    let summary = Arc::new(if compute_score {
        if let Some(board) = score_board {
            let plan = lock(&shared.score_plan).clone();
            let onsets = lock(&shared.reference_onsets)
                .clone()
                .unwrap_or_else(|| Arc::new(Vec::new()));
            if let Some(plan) = plan.as_ref() {
                add_rhythm(
                    plan,
                    onsets.as_slice(),
                    board,
                    samples.as_slice(),
                    mix_rate,
                    start_frame,
                );
            }
            board.finish()
        } else {
            ScoreSummary::unscored()
        }
    } else {
        ScoreSummary::unscored()
    });

    session.draft.duration_ms = duration_ms;
    session.draft.points = summary.points;
    session.draft.max_points = summary.max_points;
    session.draft.scoring_version = if summary.max_points > 0 {
        SCORING_VERSION
    } else {
        0
    };
    *lock(&shared.score_snapshot) = ScoreSnapshot {
        ready: summary.max_points > 0,
        summary: Arc::clone(&summary),
    };

    *lock(&shared.pending_take) = Some(Arc::new(PendingTake {
        samples: Arc::clone(&samples),
        session,
        start_frame,
        full_song,
        score: summary,
    }));
    // A normal finish (natural end or skip outro) reviews/saves the whole
    // song. An early finish keeps only the performed range.
    let play_start_frame = if full_song { 0 } else { start_frame };
    let end_frame = if full_song {
        total_frames.max(start_frame + recorded_frames)
    } else {
        start_frame + recorded_frames
    };
    *lock(&shared.preview_source) = Some(Arc::new(crate::state::PreviewSource {
        vocal: samples,
        start_frame,
        play_start_frame,
        end_frame,
        key_shift,
    }));
    *lock(&shared.recording_error) = None;
    shared.previewing.store(true, Ordering::Relaxed);
    shared.cursor.store(play_start_frame, Ordering::Relaxed);
    shared.playing.store(false, Ordering::Relaxed);
}

fn discard_pending(shared: &Shared) {
    *lock(&shared.pending_take) = None;
    *lock(&shared.preview_source) = None;
    shared.previewing.store(false, Ordering::Relaxed);
    shared.cursor.store(0, Ordering::Relaxed);
    *lock(&shared.recording_error) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_current_load_generation_is_applied() {
        assert!(result_is_current(Some(7), 7));
        // A newer load superseded generation 7 before its result arrived.
        assert!(!result_is_current(Some(8), 7));
        // No load is waiting at all, for example after a failed device query.
        assert!(!result_is_current(None, 7));
        assert!(!result_is_current(Some(7), 8));
    }

    #[test]
    fn play_waits_only_while_a_load_is_active() {
        // Play while the async load is still decoding: defer, then play.
        assert!(should_wait_for_load(false, true));
        // Sink ready: play immediately.
        assert!(!should_wait_for_load(true, true));
        // No load in flight: keep the old no-op behaviour.
        assert!(!should_wait_for_load(false, false));
    }

    #[test]
    fn native_frames_convert_between_rates() {
        assert_eq!(native_frames(48_000, 48_000, 44_100), 44_100);
        assert_eq!(native_frames(44_100, 44_100, 48_000), 48_000);
        assert_eq!(native_frames(1_000, 0, 48_000), 1_000);
    }

    #[test]
    fn reservation_covers_a_four_minute_take() {
        let sample_rate: u32 = 48_000;
        let total = sample_rate as usize * 60 * 4;
        let start = 12_345;
        let needed = record_frames_needed(total, start);
        assert_eq!(needed, total - start);

        let mut buffer: Vec<f32> = Vec::new();
        buffer.reserve_exact(record_buffer_reserve_frames(
            total,
            start,
            sample_rate,
            sample_rate,
        ));
        assert!(buffer.capacity() >= needed);
    }

    #[test]
    #[allow(clippy::same_item_push)] // Intentionally exercises the callback's Vec::push.
    fn pushing_a_whole_take_never_grows_the_reserved_buffer() {
        let total = 48_000 * 30;
        let start = 4_000;
        let mut buffer = Vec::new();
        buffer.reserve_exact(record_buffer_reserve_frames(total, start, 48_000, 48_000));
        let capacity = buffer.capacity();
        assert!(capacity >= total - start);

        // `fill_output` pushes one sample per played frame past the gate; the
        // gate starts at the take start, so the buffer ends at `total - start`.
        for _ in start..total {
            buffer.push(0.5);
        }
        assert_eq!(buffer.len(), total - start);
        assert_eq!(buffer.capacity(), capacity, "push reallocated");
    }

    #[test]
    #[allow(clippy::same_item_push)] // Intentionally exercises the callback's Vec::push.
    fn resume_and_seek_truncation_stays_within_reserved_capacity() {
        let total = 48_000 * 30;
        let start = 4_000;
        let mut buffer = Vec::new();
        buffer.reserve_exact(record_buffer_reserve_frames(total, start, 48_000, 48_000));
        let capacity = buffer.capacity();

        // ResumeRecording: truncate to the resung position, then push only
        // from the gate to the end.
        let gate = 20_000;
        buffer.resize(gate - start, 0.0);
        for _ in gate..total {
            buffer.push(0.0);
        }
        assert_eq!(buffer.len(), total - start);
        assert_eq!(buffer.capacity(), capacity);

        // Seek: same bound after resetting to an earlier target.
        let target = 10_000;
        buffer.resize(target - start, 0.0);
        for _ in target..total {
            buffer.push(0.0);
        }
        assert_eq!(buffer.len(), total - start);
        assert_eq!(buffer.capacity(), capacity);
    }

    #[test]
    fn cursor_at_or_past_the_end_needs_no_samples() {
        assert_eq!(record_frames_needed(1_000, 1_000), 0);
        assert_eq!(record_frames_needed(1_000, 2_000), 0);
        assert!(
            record_buffer_reserve_frames(1_000, 2_000, 48_000, 48_000)
                >= RECORD_BUFFER_HEADROOM_FRAMES
        );
    }

    #[test]
    fn release_blocked_truth_table() {
        // Only the all-false row lets a release tear the mix down.
        let table = [
            (false, false, false, false),
            (true, false, false, true),
            (false, true, false, true),
            (false, false, true, true),
            (true, true, false, true),
            (true, false, true, true),
            (false, true, true, true),
            (true, true, true, true),
        ];
        for (recording, saving, pending, blocked) in table {
            assert_eq!(
                release_blocked(recording, saving, pending),
                blocked,
                "recording={recording} saving={saving} pending={pending}"
            );
        }
    }

    #[test]
    fn release_marks_transport_idle_and_frees_frames() {
        let shared = Shared::default();
        shared.status.store(STATUS_READY, Ordering::Release);
        shared.total_frames.store(48_000 * 180, Ordering::Relaxed);
        shared.sample_rate.store(48_000, Ordering::Relaxed);
        shared.cursor.store(12_000, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Relaxed);
        shared.previewing.store(true, Ordering::Relaxed);
        shared.mic_available.store(true, Ordering::Relaxed);
        shared
            .pitch_reference_is_guide
            .store(true, Ordering::Relaxed);
        shared.reference_track_ready.store(true, Ordering::Relaxed);
        *lock(&shared.reference_onsets) = Some(Arc::new(Vec::new()));
        lock(&shared.levels).push_back(0.5);

        shared.mark_released();

        assert_eq!(
            shared.status.load(Ordering::Acquire),
            crate::state::STATUS_IDLE
        );
        assert_eq!(shared.total_frames.load(Ordering::Relaxed), 0);
        assert_eq!(shared.sample_rate.load(Ordering::Relaxed), 0);
        assert_eq!(shared.cursor.load(Ordering::Relaxed), 0);
        assert!(!shared.playing.load(Ordering::Relaxed));
        assert!(!shared.previewing.load(Ordering::Relaxed));
        assert!(!shared.mic_available.load(Ordering::Relaxed));
        assert!(!shared.pitch_reference_is_guide.load(Ordering::Relaxed));
        assert!(!shared.reference_track_ready.load(Ordering::Relaxed));
        assert!(lock(&shared.reference_onsets).is_none());
        assert!(lock(&shared.levels).is_empty());
    }

    #[test]
    fn mark_released_clears_preview_and_score() {
        let shared = Shared::default();
        *lock(&shared.preview_source) = Some(Arc::new(crate::state::PreviewSource {
            vocal: Arc::new(vec![0.25; 4_800]),
            start_frame: 0,
            play_start_frame: 0,
            end_frame: 4_800,
            key_shift: 0,
        }));
        *lock(&shared.score_plan) = Some(ScorePlan::default());
        *lock(&shared.score_snapshot) = ScoreSnapshot {
            ready: true,
            summary: Arc::new(ScoreSummary::unscored()),
        };

        shared.mark_released();

        assert!(lock(&shared.preview_source).is_none());
        assert!(lock(&shared.score_plan).is_none());
        assert_eq!(*lock(&shared.score_snapshot), ScoreSnapshot::default());
    }

    #[test]
    fn release_invalidates_an_in_flight_load() {
        let generation = AtomicU64::new(4);
        let mut active = Some(4_u64);

        invalidate_active_load(&mut active, &generation);

        assert!(active.is_none());
        assert_eq!(generation.load(Ordering::Acquire), 5);
        // The worker's result for the released generation no longer applies.
        assert!(!result_is_current(active, 4));
    }

    #[test]
    fn release_is_idempotent() {
        let shared = Shared::default();
        shared.total_frames.store(1_000, Ordering::Relaxed);
        shared.sample_rate.store(48_000, Ordering::Relaxed);
        let generation = AtomicU64::new(3);
        let mut active = Some(3_u64);

        shared.mark_released();
        invalidate_active_load(&mut active, &generation);
        // A second release while nothing is loaded has nothing left to clear.
        shared.mark_released();
        invalidate_active_load(&mut active, &generation);

        assert_eq!(shared.total_frames.load(Ordering::Relaxed), 0);
        assert_eq!(shared.sample_rate.load(Ordering::Relaxed), 0);
        assert_eq!(
            shared.status.load(Ordering::Acquire),
            crate::state::STATUS_IDLE
        );
        assert!(active.is_none());
        assert_eq!(generation.load(Ordering::Acquire), 5);
    }

    #[test]
    fn play_after_release_does_not_request_audio() {
        let shared = Shared::default();
        shared.sample_rate.store(48_000, Ordering::Relaxed);
        shared.total_frames.store(48_000, Ordering::Relaxed);
        shared.cursor.store(48_000, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Relaxed);
        shared.mark_released();

        // Play falls through the load-wait branch and finds no sink.
        assert!(!should_wait_for_load(false, false));
        if play_starts_transport(false) {
            shared.playing.store(true, Ordering::Relaxed);
        }
        assert!(!shared.playing.load(Ordering::Relaxed));
        // The old range is gone, so Play cannot resume the released position.
        assert_eq!(shared.cursor.load(Ordering::Relaxed), 0);
        assert_eq!(shared.total_frames.load(Ordering::Relaxed), 0);
    }
}
