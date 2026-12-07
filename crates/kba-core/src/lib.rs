//! Domain types shared by the UI, the audio engine and the app-core bridge.
//!
//! This crate must stay free of GPUI, audio-device and `app-core` types so the
//! frontend, the engine and the bridge can evolve independently.

mod recording;

pub mod leaderboard;
pub mod pitch;
pub mod scoring;
pub mod take;

pub use recording::RecordingSidecar;
pub use take::{
    DeleteFailure, DeleteOutcome, StagedMedia, TakeDraft, TakeError, TakeId, TakeRecord, TakeStore,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SongStatus {
    #[default]
    Unanalyzed,
    Queued,
    Analyzing,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SongView {
    /// Stable per-file identity (the analyzer's file hash).
    pub id: String,
    /// Absolute path of the audio file.
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Cached album-art file, when one was extracted.
    pub album_art: Option<String>,
    pub duration_ms: u64,
    pub status: SongStatus,
    /// 0..=100 while `status` is `Analyzing`.
    pub analysis_percent: Option<u8>,
    /// Failure message while `status` is `Failed`.
    pub analysis_error: Option<String>,
}

/// One configured local music folder and how many songs it contributed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryFolderView {
    pub path: String,
    pub count: usize,
}

/// A snapshot of the library as the UI sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryView {
    pub folder: String,
    pub total: usize,
    pub processed: usize,
    /// Every configured folder, including ones that currently hold no songs.
    /// Counts follow the songs loaded into this snapshot.
    pub folders: Vec<LibraryFolderView>,
    pub songs: Vec<SongView>,
}

/// One timed word (or character) inside a lyric line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LyricWord {
    pub text: String,
    pub start_ms: u32,
    pub end_ms: u32,
    /// Pinyin / romaji / romanization supplied by the analyzer.
    pub reading: Option<String>,
}

/// One timed lyric line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LyricSegment {
    pub text: String,
    pub start_ms: u32,
    pub end_ms: u32,
    pub words: Vec<LyricWord>,
}

impl LyricSegment {
    pub fn is_active(&self, position_ms: u32) -> bool {
        position_ms >= self.start_ms && position_ms < self.end_ms
    }
}

/// One saved take shown in the Works page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordingView {
    pub id: String,
    pub song_id: String,
    /// Singer/profile that saved this take. Older sidecars fall back to "我".
    pub profile: String,
    pub title: String,
    pub artist: String,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub created_unix_ms: u64,
    /// Total points earned by the take.
    pub points: u32,
    /// Maximum points available for the take (100 × valid lines).
    pub max_points: u32,
    /// Formula version used for the take; 0 = unscored.
    pub scoring_version: u32,
    /// Semitones used while singing; the saved mix already honours this.
    pub key_shift: i32,
    pub wav_path: String,
    pub flac_path: Option<String>,
    pub vocal_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileView {
    pub active: Option<String>,
    pub names: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistView {
    pub id: String,
    pub name: String,
    pub song_ids: Vec<String>,
}

/// On-disk stems for a song that finished analysis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioPathsView {
    pub instrumental: String,
    /// `None` when the song is played from the original mix (no stems).
    pub vocals: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gains {
    pub microphone: f32,
    pub instrumental: f32,
    pub guide: f32,
}

impl Default for Gains {
    fn default() -> Self {
        Self {
            microphone: 1.0,
            instrumental: 1.0,
            guide: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnalyzerState {
    Missing,
    Ready,
}
