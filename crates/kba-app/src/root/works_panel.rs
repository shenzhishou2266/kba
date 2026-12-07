//! Works panel state: the Works playback stack, lyric cache and the
//! rename/delete/remix view state.
//!
//! The panel owns only state and pure transitions. Audio transport, worker
//! threads, file dialogs, navigation and status messages stay in `RootView`,
//! which delegates here for anything that only moves state around.

use std::path::PathBuf;

use gpui::{Entity, ScrollHandle, UniformListScrollHandle, point, px};
use kba_audio::ReviewLoad;
use kba_core::{AudioPathsView, LyricSegment, RecordingView, TakeError, TakeRecord};

use crate::playback_session::PlaybackSession;
use crate::text_input::TextInput;

use super::overlay_host::{OverlayHost, OverlayId};

/// Wording shared by the remix preflight and the `RemixReady` error path.
pub(crate) const MISSING_VOCAL_STEM_MESSAGE: &str = "这条作品没有保留干声，无法重新混音";

/// The longest default export stem we hand to the file dialog.
///
/// Windows allows 255 UTF-16 units for the whole name; keeping the stem well
/// below that leaves room for `.wav` and a collision suffix the dialog may add.
const MAX_EXPORT_STEM_CHARS: usize = 120;

/// One take resolved for a remix, including the song stems fetched alongside it.
pub(crate) struct RemixSource {
    pub(crate) record: TakeRecord,
    /// Dry vocal path returned and verified by `TakeStore::remix_source`.
    pub(crate) vocal_path: PathBuf,
    pub(crate) paths: Result<AudioPathsView, String>,
}

/// Why a take could not be reopened for remixing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemixError {
    /// The take has no dry vocal on disk.
    MissingVocalStem(String),
    /// Any other store failure, rendered as text on the worker.
    Other(String),
}

impl RemixError {
    pub(crate) fn from_take_error(error: TakeError) -> Self {
        match error {
            TakeError::MissingVocalStem(id) => Self::MissingVocalStem(id),
            other => Self::Other(other.to_string()),
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::MissingVocalStem(_) => MISSING_VOCAL_STEM_MESSAGE.to_string(),
            Self::Other(error) => format!("重新混音失败：{error}"),
        }
    }
}

/// Builds the frozen `ReviewLoad` from the store record and song stems.
///
/// The sidecar is the authority for the take metadata; only the instrumental
/// and guide stems come from `bridge::audio_paths`.
pub(crate) fn review_load_from(
    record: &TakeRecord,
    vocal_path: PathBuf,
    paths: &AudioPathsView,
    directory: PathBuf,
) -> ReviewLoad {
    ReviewLoad {
        instrumental: PathBuf::from(&paths.instrumental),
        vocals: paths.vocals.clone().map(PathBuf::from),
        vocal_path,
        start_ms: record.sidecar.start_ms,
        directory,
        song_id: record.sidecar.song_id.clone(),
        profile: record.sidecar.profile.clone(),
        title: format!("{}（重混）", record.sidecar.title),
        artist: record.sidecar.artist.clone(),
        key_shift: record.sidecar.key_shift,
        points: record.sidecar.points,
        max_points: record.sidecar.max_points,
        scoring_version: record.sidecar.scoring_version,
    }
}

/// The default file name offered by the Works export dialog.
///
/// Windows rejects `\ / : * ? " < > |` and control characters, strips trailing
/// dots and spaces, and reserves the DOS device names. An empty or unusable
/// title falls back to `recording`.
pub(crate) fn export_file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| {
            if ch.is_control() {
                ' '
            } else if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .collect();

    let mut stem: String = cleaned
        .trim()
        .trim_end_matches(is_trimmed_filename_tail)
        .chars()
        .take(MAX_EXPORT_STEM_CHARS)
        .collect();
    while stem.ends_with(is_trimmed_filename_tail) {
        stem.pop();
    }

    if stem.is_empty() {
        stem.push_str("recording");
    } else if is_reserved_stem(&stem) {
        stem.insert(0, '_');
    }

    stem.push_str(".wav");
    stem
}

fn is_trimmed_filename_tail(ch: char) -> bool {
    ch == '.' || ch == ' '
}

/// Whether Windows would treat the stem as a reserved device name.
///
/// The check uses the part before the first dot, matching how `CON.txt` is
/// rejected. `COM0`/`LPT0` are not reserved.
fn is_reserved_stem(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    let base = base
        .trim_end_matches(is_trimmed_filename_tail)
        .to_ascii_uppercase();

    match base.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ if base.len() == 4 => {
            let bytes = base.as_bytes();
            (base.starts_with("COM") || base.starts_with("LPT"))
                && bytes[3].is_ascii_digit()
                && bytes[3] != b'0'
        }
        _ => false,
    }
}

/// State owned by the Works screen and its Remix continuation.
pub(crate) struct WorksPanel {
    works: PlaybackSession,
    now: Option<String>,
    focus: Option<String>,
    back_to_leaderboard: bool,
    lyrics: Vec<LyricSegment>,
    lyrics_for: Option<String>,
    confirm_delete: Option<String>,
    remix_work: Option<RecordingView>,
    rename_id: Option<String>,
    rename_input: Option<Entity<TextInput>>,
    rename_focus_pending: bool,
    /// Scroll offset of the virtualised works list; kept here so the handle
    /// survives re-renders without rebuilding the whole list.
    list_scroll: UniformListScrollHandle,
}

impl Default for WorksPanel {
    fn default() -> Self {
        Self {
            works: PlaybackSession::new(),
            now: None,
            focus: None,
            back_to_leaderboard: false,
            lyrics: Vec::new(),
            lyrics_for: None,
            confirm_delete: None,
            remix_work: None,
            rename_id: None,
            rename_input: None,
            rename_focus_pending: false,
            list_scroll: UniformListScrollHandle::new(),
        }
    }
}

impl WorksPanel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    // ─── Playback stack ──────────────────────────────────────────────

    pub(crate) fn session(&self) -> &PlaybackSession {
        &self.works
    }

    pub(crate) fn session_mut(&mut self) -> &mut PlaybackSession {
        &mut self.works
    }

    pub(crate) fn now(&self) -> Option<&str> {
        self.now.as_deref()
    }

    pub(crate) fn set_now(&mut self, id: String) {
        self.now = Some(id);
    }

    pub(crate) fn clear_now(&mut self) {
        self.now = None;
    }

    // ─── List focus and leaderboard return ───────────────────────────

    pub(crate) fn focus(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    pub(crate) fn set_focus(&mut self, id: String) {
        self.focus = Some(id);
    }

    pub(crate) fn clear_focus(&mut self) {
        self.focus = None;
    }

    /// Handle for the virtualised works list. Cloning is cheap (Rc-backed).
    pub(crate) fn list_scroll(&self) -> UniformListScrollHandle {
        self.list_scroll.clone()
    }

    /// Base handle for the painted scrollbar.
    pub(crate) fn list_scroll_handle(&self) -> ScrollHandle {
        self.list_scroll.0.borrow().base_handle.clone()
    }

    /// Returns the list to the top when the Works page is entered, so the
    /// visible row count does not depend on where the previous visit stopped.
    pub(crate) fn reset_list_scroll(&self) {
        self.list_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    pub(crate) fn back_to_leaderboard(&self) -> bool {
        self.back_to_leaderboard
    }

    pub(crate) fn set_back_to_leaderboard(&mut self, back: bool) {
        self.back_to_leaderboard = back;
    }

    // ─── Lyrics ──────────────────────────────────────────────────────

    pub(crate) fn lyrics(&self) -> &[LyricSegment] {
        &self.lyrics
    }

    pub(crate) fn lyrics_for(&self) -> Option<&str> {
        self.lyrics_for.as_deref()
    }

    /// Stores the result for `song_id`; an empty vector records the error path
    /// for the same song, matching the old `clear + set owner` behaviour.
    pub(crate) fn set_lyrics(&mut self, song_id: String, lyrics: Vec<LyricSegment>) {
        self.lyrics = lyrics;
        self.lyrics_for = Some(song_id);
    }

    pub(crate) fn clear_lyrics(&mut self) {
        self.lyrics.clear();
        self.lyrics_for = None;
    }

    // ─── Delete confirmation ─────────────────────────────────────────

    pub(crate) fn confirm_delete(&self) -> Option<&str> {
        self.confirm_delete.as_deref()
    }

    /// First click on delete: only arms the inline confirmation.
    pub(crate) fn arm_delete(&mut self, id: String) {
        self.confirm_delete = Some(id);
    }

    pub(crate) fn clear_delete(&mut self) {
        self.confirm_delete = None;
    }

    // ─── Remix ───────────────────────────────────────────────────────

    pub(crate) fn remix_work(&self) -> Option<&RecordingView> {
        self.remix_work.as_ref()
    }

    pub(crate) fn set_remix_work(&mut self, recording: RecordingView) {
        self.remix_work = Some(recording);
    }

    pub(crate) fn clear_remix_work(&mut self) {
        self.remix_work = None;
    }

    // ─── Recording rename ────────────────────────────────────────────

    pub(crate) fn rename_id(&self) -> Option<&str> {
        self.rename_id.as_deref()
    }

    pub(crate) fn rename_input(&self) -> Option<&Entity<TextInput>> {
        self.rename_input.as_ref()
    }

    pub(crate) fn rename_focus_pending(&self) -> bool {
        self.rename_focus_pending
    }

    /// Starts an inline rename; the input entity is attached right after this
    /// call because it needs a GPUI context.
    pub(crate) fn start_rename(&mut self, id: String) {
        self.rename_id = Some(id);
        self.rename_focus_pending = true;
        self.confirm_delete = None;
    }

    pub(crate) fn attach_rename_input(
        &mut self,
        input: Entity<TextInput>,
        overlays: &mut OverlayHost,
    ) {
        self.rename_input = Some(input);
        overlays.open(OverlayId::RecordingRename);
    }

    /// Clears the target and the input after save or cancel.
    pub(crate) fn clear_rename(&mut self, overlays: &mut OverlayHost) {
        self.clear_rename_payload();
        overlays.close(OverlayId::RecordingRename);
    }

    /// Payload-only clear for navigation cleanup, which already removed the
    /// id from the host.
    pub(crate) fn clear_rename_payload(&mut self) {
        self.rename_id = None;
        self.rename_input = None;
        self.rename_focus_pending = false;
    }

    pub(crate) fn clear_rename_focus(&mut self) {
        self.rename_focus_pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kba_core::{RecordingSidecar, TakeId};

    fn take(sidecar: RecordingSidecar) -> TakeRecord {
        TakeRecord {
            id: TakeId::new("take-1").unwrap(),
            sidecar,
            wav_path: PathBuf::from("C:/recordings/take-1.wav"),
            flac_path: None,
            vocal_path: Some(PathBuf::from("C:/recordings/take-1_vocal.wav")),
        }
    }

    fn paths() -> AudioPathsView {
        AudioPathsView {
            instrumental: "C:/stems/song/instrumental.wav".to_string(),
            vocals: Some("C:/stems/song/vocals.wav".to_string()),
        }
    }

    #[test]
    fn export_name_replaces_windows_illegal_characters() {
        let name = export_file_name("a\\b/c:d*e?f\"g<h>i|j\nk");
        assert_eq!(name, "a_b_c_d_e_f_g_h_i_j k.wav");
    }

    #[test]
    fn export_name_avoids_reserved_device_names() {
        for reserved in [
            "CON", "prn", "AUX", "nul", "COM1", "com9", "LPT1", "lpt9", "CON.txt",
        ] {
            let name = export_file_name(reserved);
            assert!(
                name.starts_with('_'),
                "{reserved:?} should be prefixed, got {name:?}"
            );
            assert!(name.ends_with(".wav"));
        }

        // COM0/LPT0 and ordinary names are not reserved.
        assert_eq!(export_file_name("COM0"), "COM0.wav");
        assert_eq!(export_file_name("CONSOLE"), "CONSOLE.wav");
    }

    #[test]
    fn export_name_trims_trailing_dots_and_spaces() {
        assert_eq!(export_file_name("  My Song...  "), "My Song.wav");
        assert_eq!(export_file_name("name. . ."), "name.wav");
    }

    #[test]
    fn export_name_falls_back_to_recording_for_empty_titles() {
        for title in ["", "   ", "...", ". . .", "\n\t"] {
            assert_eq!(export_file_name(title), "recording.wav", "title {title:?}");
        }
    }

    #[test]
    fn export_name_limits_the_stem_length() {
        let long = "音".repeat(300);
        let name = export_file_name(&long);
        assert_eq!(name.chars().count(), MAX_EXPORT_STEM_CHARS + 4);
        assert!(name.ends_with(".wav"));

        // A dot on the truncation boundary is trimmed as well.
        let mut boundary = "a".repeat(MAX_EXPORT_STEM_CHARS - 1);
        boundary.push('.');
        boundary.push_str("rest");
        let name = export_file_name(&boundary);
        assert_eq!(
            name,
            format!("{}.wav", "a".repeat(MAX_EXPORT_STEM_CHARS - 1))
        );
    }

    #[test]
    fn panel_now_set_and_clear() {
        let mut panel = WorksPanel::new();
        assert_eq!(panel.now(), None);
        panel.set_now("take-1".to_string());
        assert_eq!(panel.now(), Some("take-1"));
        panel.clear_now();
        assert_eq!(panel.now(), None);
    }

    #[test]
    fn delete_confirmation_is_a_second_step() {
        let mut panel = WorksPanel::new();
        assert_eq!(panel.confirm_delete(), None);

        panel.arm_delete("take-1".to_string());
        assert_eq!(panel.confirm_delete(), Some("take-1"));

        // A different row replaces the armed one, and clearing disarms it.
        panel.arm_delete("take-2".to_string());
        assert_eq!(panel.confirm_delete(), Some("take-2"));
        panel.clear_delete();
        assert_eq!(panel.confirm_delete(), None);
    }

    #[test]
    fn rename_state_tracks_target_and_focus_request() {
        let mut panel = WorksPanel::new();
        assert_eq!(panel.rename_id(), None);
        assert!(!panel.rename_focus_pending());

        panel.arm_delete("take-1".to_string());
        panel.start_rename("take-1".to_string());
        assert_eq!(panel.rename_id(), Some("take-1"));
        assert!(panel.rename_focus_pending());
        assert_eq!(panel.confirm_delete(), None);

        panel.clear_rename_focus();
        assert!(!panel.rename_focus_pending());

        panel.clear_rename(&mut OverlayHost::new());
        assert_eq!(panel.rename_id(), None);
        assert!(panel.rename_input().is_none());
    }

    #[test]
    fn lyrics_are_owned_by_their_song() {
        let mut panel = WorksPanel::new();
        assert!(panel.lyrics().is_empty());
        assert_eq!(panel.lyrics_for(), None);

        panel.set_lyrics(
            "song-1".to_string(),
            vec![LyricSegment {
                start_ms: 1_000,
                end_ms: 2_000,
                text: "hello".to_string(),
                ..LyricSegment::default()
            }],
        );
        assert_eq!(panel.lyrics_for(), Some("song-1"));
        assert_eq!(panel.lyrics().len(), 1);

        // The error path keeps the owner but clears the lines.
        panel.set_lyrics("song-1".to_string(), Vec::new());
        assert_eq!(panel.lyrics_for(), Some("song-1"));
        assert!(panel.lyrics().is_empty());

        panel.clear_lyrics();
        assert_eq!(panel.lyrics_for(), None);
        assert!(panel.lyrics().is_empty());
    }

    #[test]
    fn leaderboard_return_flag_round_trips() {
        let mut panel = WorksPanel::new();
        assert!(!panel.back_to_leaderboard());
        panel.set_back_to_leaderboard(true);
        assert!(panel.back_to_leaderboard());
        panel.set_back_to_leaderboard(false);
        assert!(!panel.back_to_leaderboard());
    }

    #[test]
    fn remix_and_focus_clear_independently() {
        let mut panel = WorksPanel::new();
        panel.set_focus("take-1".to_string());
        assert_eq!(panel.focus(), Some("take-1"));

        panel.set_remix_work(RecordingView {
            id: "take-1".to_string(),
            title: "Take One".to_string(),
            ..RecordingView::default()
        });
        assert_eq!(
            panel.remix_work().map(|work| work.id.as_str()),
            Some("take-1")
        );

        panel.clear_focus();
        panel.clear_remix_work();
        assert_eq!(panel.focus(), None);
        assert!(panel.remix_work().is_none());
    }

    #[test]
    fn missing_vocal_stem_keeps_the_existing_wording() {
        let error = RemixError::from_take_error(TakeError::MissingVocalStem("take-1".to_string()));
        assert_eq!(error, RemixError::MissingVocalStem("take-1".to_string()));
        assert_eq!(error.message(), MISSING_VOCAL_STEM_MESSAGE);
    }

    #[test]
    fn other_remix_errors_are_prefixed_for_the_status_line() {
        let error = RemixError::from_take_error(TakeError::NotFound("take-1".to_string()));
        assert!(matches!(error, RemixError::Other(_)));
        assert!(error.message().starts_with("重新混音失败："));
    }

    #[test]
    fn review_load_is_built_from_the_store_record() {
        let record = take(RecordingSidecar {
            song_id: "song-1".to_string(),
            profile: "alice".to_string(),
            title: "My Take".to_string(),
            artist: "Alice".to_string(),
            start_ms: 12_000,
            duration_ms: 30_000,
            sample_rate: 44_100,
            points: 880,
            max_points: 1_000,
            scoring_version: 2,
            key_shift: -2,
            wav: "take-1.wav".to_string(),
            flac: None,
            vocal: Some("take-1_vocal.wav".to_string()),
            created_unix_ms: 1_700_000_000_000,
        });

        let load = review_load_from(
            &record,
            PathBuf::from("C:/recordings/take-1_vocal.wav"),
            &paths(),
            PathBuf::from("C:/recordings"),
        );

        assert_eq!(load.song_id, "song-1");
        assert_eq!(load.profile, "alice");
        assert_eq!(load.title, "My Take（重混）");
        assert_eq!(load.artist, "Alice");
        assert_eq!(load.start_ms, 12_000);
        assert_eq!(load.key_shift, -2);
        assert_eq!(load.points, 880);
        assert_eq!(load.max_points, 1_000);
        assert_eq!(load.scoring_version, 2);
        assert_eq!(
            load.vocal_path,
            PathBuf::from("C:/recordings/take-1_vocal.wav")
        );
        assert_eq!(
            load.instrumental,
            PathBuf::from("C:/stems/song/instrumental.wav")
        );
        assert_eq!(load.vocals, Some(PathBuf::from("C:/stems/song/vocals.wav")));
        assert_eq!(load.directory, PathBuf::from("C:/recordings"));
    }
}
