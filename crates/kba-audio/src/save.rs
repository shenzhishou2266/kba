//! Engine-owned take save worker.
//!
//! `Command::SaveTake` only prepares an `Arc` snapshot of the take and spawns a
//! short-lived worker; rendering, WAV/FLAC writing and the `TakeStore` commit
//! happen on that thread so the control loop keeps answering Play/Pause/Seek/
//! Gain commands.
//!
//! Concurrency is guarded by a private save generation. Every new save (and
//! every cancel) advances it; a worker may only publish `last_recording` or
//! clear `pending_take`/preview state while its generation is still current.
//! Cancelling is cooperative and is polled by the pipeline, so `Shutdown` does
//! not wait for a full-song mix or FLAC encode.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

use crate::mixer::Mix;
use crate::recording::{PendingTake, SaveError, save_input, save_recording_cancellable};
use crate::state::{RecordingResult, SaveStage, Shared, lock};

/// Everything the worker needs, captured before the control thread returns.
struct SaveJob {
    shared: Arc<Shared>,
    mix: Arc<Mix>,
    take: Arc<PendingTake>,
    generation: u64,
    backing_gain: f32,
    vocal_gain: f32,
}

/// How a finished save must be applied to the shared state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveStatus {
    Committed,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveEffect {
    /// Commit succeeded and this job is still current: publish it and clear
    /// the pending take/preview.
    Publish,
    /// Deliberately abandoned: never publish, never clear the pending take.
    Abandon,
    /// A real error for the current take: report it and keep the take so the
    /// user can retry.
    ReportFailure,
    /// A newer save or a cancel superseded this job: touch nothing.
    Ignore,
}

/// Pure completion decision: generation first, then whether a cancel arrived.
///
/// A committed take wins over a concurrent cancel: the store's sidecar rename is
/// the point of no return. Staleness is still enforced by the generation, so a
/// commit that lands while a Load/discard/new save already invalidated this job
/// never publishes into the newer session. Cancelled or cancelled-failed jobs
/// never report an error to the user.
pub(crate) fn decide(
    generation: u64,
    current_generation: u64,
    cancelled: bool,
    status: SaveStatus,
) -> SaveEffect {
    if generation != current_generation {
        return SaveEffect::Ignore;
    }
    match status {
        SaveStatus::Committed => SaveEffect::Publish,
        SaveStatus::Cancelled => SaveEffect::Abandon,
        SaveStatus::Failed if cancelled => SaveEffect::Abandon,
        SaveStatus::Failed => SaveEffect::ReportFailure,
    }
}

enum SaveFinish {
    Committed(RecordingResult, Option<String>),
    Cancelled,
    Failed(String),
}

impl SaveFinish {
    fn status(&self) -> SaveStatus {
        match self {
            Self::Committed(..) => SaveStatus::Committed,
            Self::Cancelled => SaveStatus::Cancelled,
            Self::Failed(..) => SaveStatus::Failed,
        }
    }
}

impl SaveJob {
    fn run(self) {
        let Self {
            shared,
            mix,
            take,
            generation,
            backing_gain,
            vocal_gain,
        } = self;
        let cancelled = || shared.save_cancelled(generation);
        let progress = |value: u8| shared.set_save_progress(generation, value);
        let stage = |stage: SaveStage| shared.set_save_stage(generation, stage);

        // A normal finisher saves the whole song timeline, with the skipped
        // intro/outro expressed by a timeline offset instead of a padded copy.
        // An early finish saves only the performed range. Either way the worker
        // only ever holds one render block.
        let mut session = take.session.clone();
        let input = save_input(&take, mix.frames);
        if take.full_song {
            // The sidecar of a whole-song take starts at the song's start even
            // when the performance began later.
            session.draft.start_ms = 0;
        }

        let outcome = save_recording_cancellable(
            &session,
            &input,
            &mix,
            backing_gain,
            vocal_gain,
            &progress,
            &stage,
            &cancelled,
        );
        let finish = match outcome {
            Ok((result, warning)) => SaveFinish::Committed(result, warning),
            Err(SaveError::Cancelled) => SaveFinish::Cancelled,
            Err(SaveError::Failed(error)) => SaveFinish::Failed(error),
        };
        apply_finish(&shared, generation, finish);
    }
}

/// Applies a finished save to the shared state under the save lock, so a
/// concurrent Load/discard/new save either sees the publish or invalidates it,
/// never a half-written result.
fn apply_finish(shared: &Shared, generation: u64, finish: SaveFinish) {
    let _guard = lock(&shared.save_lock);
    let current = shared.save_generation.load(Ordering::Acquire);
    let cancelled = shared.save_cancel.load(Ordering::Acquire);
    let effect = decide(generation, current, cancelled, finish.status());

    match effect {
        SaveEffect::Publish => {
            let SaveFinish::Committed(result, warning) = finish else {
                return;
            };
            *lock(&shared.last_recording) = Some(result);
            *lock(&shared.recording_error) = warning;
            *lock(&shared.pending_take) = None;
            *lock(&shared.preview_source) = None;
            shared.previewing.store(false, Ordering::Relaxed);
            shared.playing.store(false, Ordering::Relaxed);
            shared.cursor.store(0, Ordering::Relaxed);
            shared.save_progress.store(100, Ordering::Relaxed);
            shared.saving_recording.store(false, Ordering::Release);
        }
        SaveEffect::Abandon => {
            shared.saving_recording.store(false, Ordering::Release);
        }
        SaveEffect::ReportFailure => {
            if let SaveFinish::Failed(error) = finish {
                *lock(&shared.recording_error) = Some(error);
            }
            shared.save_progress.store(100, Ordering::Relaxed);
            shared.saving_recording.store(false, Ordering::Release);
        }
        SaveEffect::Ignore => {}
    }
}

/// Validates the pending take and starts a worker. Returning from this function
/// does not wait for any render or encode work.
///
/// `slot` owns the last worker handle; the new worker joins its predecessor
/// first, so a cancelled worker finishing late can never run alongside a newer
/// one, and joining the newest handle at shutdown joins the whole chain.
pub(crate) fn spawn_save(
    shared: &Arc<Shared>,
    mix: Option<Arc<Mix>>,
    slot: &mut Option<JoinHandle<()>>,
) -> Result<(), String> {
    if shared.saving_recording.load(Ordering::Acquire) {
        return Err("正在保存上一段录音".to_string());
    }

    let Some(take) = lock(&shared.pending_take).clone() else {
        return Ok(());
    };
    let Some(mix) = mix else {
        return Err("伴奏已经卸载，无法生成混音".to_string());
    };
    let backing_gain = f32::from_bits(shared.review_backing_gain.load(Ordering::Relaxed));
    let vocal_gain = f32::from_bits(shared.review_vocal_gain.load(Ordering::Relaxed));

    let generation = shared.begin_save();
    let job = SaveJob {
        shared: Arc::clone(shared),
        mix,
        take,
        generation,
        backing_gain,
        vocal_gain,
    };
    let previous = slot.take();
    let spawned = std::thread::Builder::new()
        .name("kba-save".to_string())
        .spawn(move || {
            if let Some(previous) = previous {
                let _ = previous.join();
            }
            job.run();
        });

    match spawned {
        Ok(handle) => {
            *slot = Some(handle);
            Ok(())
        }
        Err(error) => {
            // Undo the started save epoch so the UI is not stuck in "saving".
            shared.cancel_save();
            Err(format!("无法启动保存线程: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::recording::{PendingTake, TakeSession};
    use crate::state::PreviewSource;

    fn pending_take() -> Arc<PendingTake> {
        Arc::new(PendingTake {
            samples: Arc::new(vec![0.1, 0.2, 0.3, 0.4]),
            session: TakeSession {
                directory: PathBuf::from("recordings"),
                draft: kba_core::TakeDraft {
                    song_id: "song".to_string(),
                    profile: "tester".to_string(),
                    title: "Take".to_string(),
                    artist: "KBA".to_string(),
                    start_ms: 0,
                    duration_ms: 1,
                    sample_rate: 8_000,
                    points: 500,
                    max_points: 1_000,
                    scoring_version: 2,
                    key_shift: 0,
                    created_unix_ms: 0,
                },
            },
            start_frame: 0,
            full_song: false,
            score: Arc::new(kba_core::scoring::ScoreSummary::unscored()),
        })
    }

    fn preview() -> Arc<PreviewSource> {
        Arc::new(PreviewSource {
            vocal: Arc::new(vec![0.1, 0.2]),
            start_frame: 0,
            play_start_frame: 0,
            end_frame: 2,
            key_shift: 0,
        })
    }

    fn recording_result() -> RecordingResult {
        RecordingResult {
            wav_path: PathBuf::from("recordings/take.wav"),
            flac_path: None,
            vocal_path: None,
            start_ms: 0,
            duration_ms: 1,
            sample_rate: 8_000,
            points: 500,
            max_points: 1_000,
            scoring_version: 2,
        }
    }

    /// Shared with generation 7, an active save and a pending take/preview.
    fn shared_saving() -> Arc<Shared> {
        let shared = Shared::default();
        shared.save_generation.store(7, Ordering::Release);
        shared.saving_recording.store(true, Ordering::Release);
        shared.save_progress.store(42, Ordering::Relaxed);
        *lock(&shared.pending_take) = Some(pending_take());
        *lock(&shared.preview_source) = Some(preview());
        shared.previewing.store(true, Ordering::Relaxed);
        Arc::new(shared)
    }

    #[test]
    fn decide_ignores_stale_generation_and_honours_cancel() {
        assert_eq!(
            decide(6, 7, false, SaveStatus::Committed),
            SaveEffect::Ignore
        );
        assert_eq!(
            decide(7, 7, false, SaveStatus::Committed),
            SaveEffect::Publish
        );
        // The commit point is final: a cancel that lands afterwards cannot
        // unpublish a take that already has a sidecar.
        assert_eq!(
            decide(7, 7, true, SaveStatus::Committed),
            SaveEffect::Publish
        );
        assert_eq!(decide(7, 7, true, SaveStatus::Failed), SaveEffect::Abandon);
        assert_eq!(
            decide(7, 7, false, SaveStatus::Failed),
            SaveEffect::ReportFailure
        );
    }

    #[test]
    fn stale_worker_cannot_clear_pending_take_or_preview() {
        let shared = shared_saving();

        apply_finish(&shared, 6, SaveFinish::Committed(recording_result(), None));

        assert!(lock(&shared.pending_take).is_some(), "pending take kept");
        assert!(
            lock(&shared.preview_source).is_some(),
            "preview source kept"
        );
        assert!(lock(&shared.last_recording).is_none());
        assert!(shared.saving_recording.load(Ordering::Relaxed));
        assert_eq!(shared.save_progress.load(Ordering::Relaxed), 42);
    }

    #[test]
    fn cancelled_worker_publishes_nothing_and_keeps_the_take() {
        let shared = shared_saving();

        apply_finish(&shared, 7, SaveFinish::Cancelled);

        assert!(lock(&shared.last_recording).is_none(), "nothing published");
        assert!(lock(&shared.pending_take).is_some(), "take kept for retry");
        assert!(
            lock(&shared.recording_error).is_none(),
            "cancel is not an error"
        );
        assert!(!shared.saving_recording.load(Ordering::Relaxed));
    }

    #[test]
    fn committed_worker_publishes_and_clears_review_state() {
        let shared = shared_saving();
        *lock(&shared.recording_error) = Some("old error".to_string());

        apply_finish(&shared, 7, SaveFinish::Committed(recording_result(), None));

        assert_eq!(
            lock(&shared.last_recording).clone(),
            Some(recording_result())
        );
        assert!(lock(&shared.pending_take).is_none());
        assert!(lock(&shared.preview_source).is_none());
        assert!(!shared.previewing.load(Ordering::Relaxed));
        assert!(lock(&shared.recording_error).is_none());
        assert!(!shared.saving_recording.load(Ordering::Relaxed));
        assert_eq!(shared.save_progress.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn failed_worker_keeps_pending_for_retry_and_reports_error() {
        let shared = shared_saving();

        apply_finish(
            &shared,
            7,
            SaveFinish::Failed("保存录音失败：磁盘已满".to_string()),
        );

        assert!(lock(&shared.last_recording).is_none());
        assert!(lock(&shared.pending_take).is_some(), "retry needs the take");
        assert_eq!(
            lock(&shared.recording_error).as_deref(),
            Some("保存录音失败：磁盘已满")
        );
        assert!(!shared.saving_recording.load(Ordering::Relaxed));
        assert_eq!(shared.save_progress.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn begin_save_clears_cancel_and_advances_generation() {
        let shared = Shared::default();
        shared.save_cancel.store(true, Ordering::Release);
        shared.save_generation.store(3, Ordering::Release);

        let generation = shared.begin_save();

        assert_eq!(generation, 4);
        assert!(!shared.save_cancel.load(Ordering::Relaxed));
        assert!(shared.saving_recording.load(Ordering::Relaxed));

        shared.cancel_save();
        assert!(shared.save_cancel.load(Ordering::Relaxed));
        assert_eq!(shared.save_generation.load(Ordering::Relaxed), 5);
        assert!(!shared.saving_recording.load(Ordering::Relaxed));
    }
}
