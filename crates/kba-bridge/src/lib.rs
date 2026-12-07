//! Facade over the reused Nightingale core (`app-core`) and the analyzer.
//!
//! `app-core` is synchronous and owns process-wide state. Every function here
//! that touches the database, the filesystem walker or the analyzer must run on
//! a worker thread; only [`data_dir`] and [`is_ready`] are cheap enough for
//! startup checks.
//!
//! The UI never sees `app-core` types: everything is mapped to `kba-core`
//! views before it crosses this boundary.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use kba_core::{
    AnalyzerState, AudioPathsView, LibraryFolderView, LibraryView, LyricSegment, LyricWord,
    PlaylistView, ProfileView, RecordingView, SongStatus, SongView, TakeError, TakeRecord,
    TakeStore,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod json_file;

static INIT: OnceLock<Result<(), String>> = OnceLock::new();
static LIBRARY_INIT: OnceLock<Result<(), String>> = OnceLock::new();

/// Portable layout: `data` sits next to the executable.
///
/// `KBA_DATA_DIR` overrides it; `cargo run` sets that to the workspace `data`
/// directory through `.cargo/config.toml`, so dev and packaged builds agree.
pub fn data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("KBA_DATA_DIR") {
        let path = PathBuf::from(path);
        return std::path::absolute(&path).unwrap_or(path);
    }

    exe_dir().join("data")
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Recordings live beside the library, inside the portable `data` folder.
pub fn recordings_dir() -> PathBuf {
    data_dir().join("recordings")
}

/// Lists saved takes from the shared take store, newest first.
pub fn recordings() -> Vec<RecordingView> {
    TakeStore::new(recordings_dir())
        .list()
        .into_iter()
        .map(view_from_take)
        .collect()
}

/// Maps one store record to the Works-page view.
///
/// The store already resolves media inside the recordings root, checks that the
/// WAV exists and sorts newest first; the only projection left here is the
/// profile fallback and the lossy absolute paths.
fn view_from_take(record: TakeRecord) -> RecordingView {
    let TakeRecord {
        id,
        sidecar,
        wav_path,
        flac_path,
        vocal_path,
    } = record;

    RecordingView {
        id: id.into_string(),
        song_id: sidecar.song_id,
        profile: if sidecar.profile.trim().is_empty() {
            "我".to_string()
        } else {
            sidecar.profile
        },
        title: sidecar.title,
        artist: sidecar.artist,
        start_ms: sidecar.start_ms,
        duration_ms: sidecar.duration_ms,
        created_unix_ms: sidecar.created_unix_ms,
        points: sidecar.points,
        max_points: sidecar.max_points,
        scoring_version: sidecar.scoring_version,
        key_shift: sidecar.key_shift,
        wav_path: wav_path.to_string_lossy().into_owned(),
        flac_path: flac_path.map(|path| path.to_string_lossy().into_owned()),
        vocal_path: vocal_path.map(|path| path.to_string_lossy().into_owned()),
    }
}

/// User-facing wording for a store failure.
///
/// Only I/O failures need a caller prefix; the remaining variants already name
/// the problem. The wording stays here because the store only reports
/// mechanism errors.
fn take_error_message(error: TakeError, action: &str) -> String {
    match error {
        TakeError::InvalidId(_) => "非法的作品 id".to_string(),
        TakeError::InvalidTitle(reason) => match reason {
            "empty" => "名称不能为空".to_string(),
            "too long" => "名称过长".to_string(),
            _ => "名称不正确".to_string(),
        },
        TakeError::NotFound(_) => "作品不存在".to_string(),
        TakeError::CorruptSidecar(_) => "作品元数据格式不正确".to_string(),
        TakeError::AlreadyExists(id) => format!("作品已存在: {id}"),
        TakeError::MissingWav(path) => format!("作品音频文件缺失: {}", path.display()),
        TakeError::MissingMedia(path) => format!("作品媒体文件缺失: {}", path.display()),
        TakeError::PathOutsideRoot(path) => {
            format!("作品文件路径超出录音目录: {}", path.display())
        }
        TakeError::ExportTargetExists(path) => format!("导出目标已存在: {}", path.display()),
        TakeError::SourceEqualsTarget => "导出目标不能是作品本身".to_string(),
        TakeError::MissingVocalStem(_) => "这条作品没有保留干声，无法重新混音".to_string(),
        TakeError::Io(error) => format!("{action}: {error}"),
    }
}

/// Changes the display title stored in a recording's sidecar.
pub fn rename_recording(id: &str, title: &str) -> Result<(), String> {
    json_file::safe_id(id)?;
    TakeStore::new(recordings_dir())
        .rename(id, title)
        .map(|_| ())
        .map_err(|error| take_error_message(error, "无法写入作品"))
}

/// Removes a saved take and its sidecar.
///
/// The store treats a missing file as already deleted and keeps the sidecar
/// when a media file cannot be removed, so a partial failure can be retried.
pub fn delete_recording(id: &str) -> Result<(), String> {
    json_file::safe_id(id)?;
    let outcome = TakeStore::new(recordings_dir())
        .delete(id)
        .map_err(|error| take_error_message(error, "删除作品失败"))?;

    if outcome.failed.is_empty() {
        return Ok(());
    }

    let failures = outcome
        .failed
        .iter()
        .map(|failure| format!("{} ({})", failure.path.display(), failure.error))
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!(
        "删除作品失败: {} 个文件未能删除: {failures}；请关闭占用该文件的程序后重试",
        outcome.failed.len()
    ))
}

/// Copies a saved take's WAV to `target`, overwriting only when asked.
pub fn export_recording(id: &str, target: &Path, overwrite: bool) -> Result<(), String> {
    TakeStore::new(recordings_dir())
        .export(id, target, overwrite)
        .map_err(|error| take_error_message(error, "导出失败"))
}

// ─── Local playlists ─────────────────────────────────────────────────

#[derive(Default, Serialize, Deserialize)]
struct PlaylistFile {
    #[serde(default)]
    playlists: Vec<PlaylistStore>,
}

#[derive(Serialize, Deserialize)]
struct PlaylistStore {
    id: String,
    name: String,
    #[serde(default)]
    song_ids: Vec<String>,
}

fn playlists_path() -> PathBuf {
    data_dir().join("playlists.json")
}

fn load_playlist_file() -> Result<PlaylistFile, String> {
    let path = playlists_path();
    if !path.is_file() {
        return Ok(PlaylistFile::default());
    }
    match json_file::read(&path) {
        Ok(Some(file)) => Ok(file),
        // The file disappeared between the check and the read.
        Ok(None) => Ok(PlaylistFile::default()),
        Err(json_file::ReadError::Parse(error)) => Err(format!("解析播放列表失败: {error}")),
        Err(error) => Err(format!("读取播放列表失败: {error}")),
    }
}

fn save_playlist_file(file: &PlaylistFile) -> Result<(), String> {
    json_file::write(&playlists_path(), file).map_err(|error| match error {
        json_file::WriteError::CreateDir(error) => format!("创建播放列表目录失败: {error}"),
        json_file::WriteError::Serialize(error) => format!("序列化播放列表失败: {error}"),
        json_file::WriteError::Write(error) => format!("写入播放列表失败: {error}"),
        json_file::WriteError::Rename(error) => format!("替换播放列表失败: {error}"),
    })
}

fn map_playlists(file: PlaylistFile) -> Vec<PlaylistView> {
    file.playlists
        .into_iter()
        .map(|playlist| PlaylistView {
            id: playlist.id,
            name: playlist.name,
            song_ids: playlist.song_ids,
        })
        .collect()
}

pub fn playlists() -> Result<Vec<PlaylistView>, String> {
    load_playlist_file().map(map_playlists)
}

pub fn create_playlist(name: &str) -> Result<PlaylistView, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("播放列表名称不能为空".to_string());
    }
    if name.chars().count() > 80 {
        return Err("播放列表名称不能超过 80 个字符".to_string());
    }

    let mut file = load_playlist_file()?;
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let mut suffix = 0u32;
    let id = loop {
        let candidate = format!("pl-{base}-{suffix}");
        if !file
            .playlists
            .iter()
            .any(|playlist| playlist.id == candidate)
        {
            break candidate;
        }
        suffix += 1;
    };

    file.playlists.push(PlaylistStore {
        id: id.clone(),
        name: name.to_string(),
        song_ids: Vec::new(),
    });
    save_playlist_file(&file)?;
    Ok(PlaylistView {
        id,
        name: name.to_string(),
        song_ids: Vec::new(),
    })
}

pub fn rename_playlist(id: &str, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("播放列表名称不能为空".to_string());
    }
    if name.chars().count() > 80 {
        return Err("播放列表名称不能超过 80 个字符".to_string());
    }
    let mut file = load_playlist_file()?;
    let playlist = file
        .playlists
        .iter_mut()
        .find(|playlist| playlist.id == id)
        .ok_or_else(|| "播放列表不存在".to_string())?;
    playlist.name = name.to_string();
    save_playlist_file(&file)
}

pub fn delete_playlist(id: &str) -> Result<(), String> {
    let mut file = load_playlist_file()?;
    let before = file.playlists.len();
    file.playlists.retain(|playlist| playlist.id != id);
    if file.playlists.len() == before {
        return Err("播放列表不存在".to_string());
    }
    save_playlist_file(&file)
}

pub fn add_song_to_playlist(playlist_id: &str, song_id: &str) -> Result<(), String> {
    let mut file = load_playlist_file()?;
    let playlist = file
        .playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .ok_or_else(|| "播放列表不存在".to_string())?;
    if !playlist.song_ids.iter().any(|id| id == song_id) {
        playlist.song_ids.push(song_id.to_string());
    }
    save_playlist_file(&file)
}

pub fn remove_song_from_playlist(playlist_id: &str, song_id: &str) -> Result<(), String> {
    let mut file = load_playlist_file()?;
    let playlist = file
        .playlists
        .iter_mut()
        .find(|playlist| playlist.id == playlist_id)
        .ok_or_else(|| "播放列表不存在".to_string())?;
    playlist.song_ids.retain(|id| id != song_id);
    save_playlist_file(&file)
}

// ─── Profiles ────────────────────────────────────────────────────────

/// Loads the profile file. Scores are read from the saved recordings, not
/// from the old app-core score history.
pub fn profiles() -> Result<ProfileView, String> {
    let store = app_core::ProfileStore::load();
    Ok(ProfileView {
        active: store.active,
        names: store.profiles,
    })
}

/// Ensures at least one profile exists and that the active one is valid.
pub fn ensure_profile() -> Result<ProfileView, String> {
    let mut store = app_core::ProfileStore::load();
    if store.profiles.is_empty() {
        store.create_profile("我".to_string());
    } else if !store
        .active
        .as_deref()
        .is_some_and(|active| store.profiles.iter().any(|profile| profile == active))
    {
        let first = store.profiles[0].clone();
        store.switch_profile(&first);
    }
    Ok(ProfileView {
        active: store.active,
        names: store.profiles,
    })
}

/// Switches to a profile, creating it when the name is new.
pub fn switch_profile(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("档案名称不能为空".to_string());
    }

    let mut store = app_core::ProfileStore::load();
    if store.profiles.iter().any(|profile| profile == name) {
        store.switch_profile(name);
    } else {
        store.create_profile(name.to_string());
    }
    Ok(())
}

/// Points `app-core` at kba's own data directory, before any config access.
pub fn init() -> Result<(), String> {
    INIT.get_or_init(init_inner).clone()
}

fn init_inner() -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    app_core::set_default_data_path(dir)
}

/// Opens the SQLite library once. Must run on a worker thread.
fn ensure_library() -> Result<(), String> {
    LIBRARY_INIT
        .get_or_init(|| app_core::init_library().map_err(|error| error.to_string()))
        .clone()
}

/// Cheap readiness probe. Safe to call before the window opens.
pub fn is_ready() -> bool {
    app_core::is_ready()
}

pub fn analyzer_state() -> AnalyzerState {
    if is_ready() {
        AnalyzerState::Ready
    } else {
        AnalyzerState::Missing
    }
}

// ─── Microphone settings ─────────────────────────────────────────────

/// Reads the microphone preference from the shared `app-core` config.
///
/// Must run on a worker thread because it may rewrite `config.json` while
/// applying defaults.
pub fn audio_settings() -> AudioSettings {
    let config = app_core::AppConfig::load();
    AudioSettings {
        preferred_mic: config
            .preferred_mic
            .clone()
            .filter(|name| !name.trim().is_empty()),
        latency_ms: (config.mic_latency_compensation_sec() * 1000.0)
            .round()
            .clamp(0.0, 500.0) as u32,
    }
}

/// Persists the microphone preference into the shared `app-core` config.
/// Must run on a worker thread.
pub fn save_audio_settings(settings: &AudioSettings) {
    let mut config = app_core::AppConfig::load();
    config.preferred_mic = settings
        .preferred_mic
        .clone()
        .filter(|name| !name.trim().is_empty());
    config.mic_latency_compensation_sec = Some(settings.latency_ms.min(500) as f64 / 1000.0);
    config.save();
}

// ─── UI preferences ──────────────────────────────────────────────────

/// UI preferences that belong to kba rather than `app-core`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSettings {
    /// `"dark"` or `"light"`.
    pub theme: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: default_theme(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct UiSettingsFile {
    #[serde(default = "default_theme")]
    theme: String,
}

impl Default for UiSettingsFile {
    fn default() -> Self {
        Self {
            theme: default_theme(),
        }
    }
}

fn default_theme() -> String {
    "dark".to_string()
}

fn ui_settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// Reads the persisted UI preferences. Small enough for the startup path;
/// missing or malformed files fall back to the defaults.
pub fn ui_settings() -> UiSettings {
    let Ok(Some(file)) = json_file::read::<UiSettingsFile>(&ui_settings_path()) else {
        return UiSettings::default();
    };
    let theme = match file.theme.as_str() {
        "light" => "light",
        _ => "dark",
    };
    UiSettings {
        theme: theme.to_string(),
    }
}

/// Persists the UI preferences. Must run on a worker thread.
pub fn save_ui_settings(settings: &UiSettings) -> Result<(), String> {
    let file = UiSettingsFile {
        theme: settings.theme.clone(),
    };
    json_file::write(&ui_settings_path(), &file).map_err(|error| match error {
        json_file::WriteError::CreateDir(error) => format!("创建设置目录失败: {error}"),
        json_file::WriteError::Serialize(error) => format!("序列化设置失败: {error}"),
        json_file::WriteError::Write(error) => format!("写入设置失败: {error}"),
        json_file::WriteError::Rename(error) => format!("替换设置失败: {error}"),
    })
}

// ─── First-run setup ─────────────────────────────────────────────────

/// Microphone settings shared by the UI, the audio engine and `app-core`'s
/// existing audio configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSettings {
    /// Human-readable device name; `None` follows the system default.
    pub preferred_mic: Option<String>,
    /// Round-trip latency compensation in milliseconds.
    pub latency_ms: u32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            preferred_mic: None,
            latency_ms: 80,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SetupProgress {
    /// Human-readable step name (already localized).
    pub step: String,
    pub percent: u8,
    /// Detail line emitted by `app-core` (kept as-is).
    pub action: String,
}

fn step_label(step: &app_core::SetupStep) -> &'static str {
    match step {
        app_core::SetupStep::MigrateData => "迁移数据",
        app_core::SetupStep::ClearVendor => "清理旧安装",
        app_core::SetupStep::Ffmpeg => "下载 ffmpeg",
        app_core::SetupStep::Uv => "下载 uv",
        app_core::SetupStep::Python => "安装 Python",
        app_core::SetupStep::Venv => "创建虚拟环境",
        app_core::SetupStep::Dependencies => "安装分析依赖",
        app_core::SetupStep::ExtractScripts => "写入分析脚本",
        app_core::SetupStep::Videos => "下载背景视频",
        app_core::SetupStep::Finish => "完成",
    }
}

/// Runs the vendor installer on the calling thread, reporting progress through
/// `on_progress`. The caller is responsible for putting this on a worker.
///
/// Guarded by [`is_ready`]: a ready install is never passed to
/// `run_vendor_setup`, because that function clears the vendor directory first.
pub fn run_vendor_setup(on_progress: impl FnMut(SetupProgress) + Send) -> Result<(), String> {
    if is_ready() {
        return Ok(());
    }

    let mut on_progress = on_progress;
    let mut report = move |progress: app_core::SetupProgress| {
        on_progress(SetupProgress {
            step: step_label(&progress.step).to_string(),
            percent: progress.percent.min(100) as u8,
            action: progress.action,
        });
    };

    app_core::run_vendor_setup(app_core::SetupFolders::default(), &mut report, |_| Ok(()))
}

// ─── Library ─────────────────────────────────────────────────────────

/// Loads every song and folds in the persisted analysis queue.
///
/// Must run on a worker thread: this opens SQLite and reads the queue table.
pub fn library_view() -> Result<LibraryView, String> {
    ensure_library()?;

    // Load the queue once and hand it to the store so `analysis_busy_count`
    // and the per-song mapping share the same snapshot.
    let queue = app_core::AnalysisQueue::load();
    let store = app_core::SongsStore::load_all_with(&queue);

    let configured = configured_folders();
    let counts = folder_counts(&configured, &store.processed);
    let folders = configured
        .into_iter()
        .zip(counts)
        .map(|(path, count)| LibraryFolderView {
            path: path.to_string_lossy().into_owned(),
            count,
        })
        .collect();

    let songs = store
        .processed
        .iter()
        .map(|song| {
            let entry = if song.is_analyzed {
                None
            } else {
                queue.entries.get(&song.file_hash)
            };
            map_song(song, entry)
        })
        .collect();

    Ok(LibraryView {
        folder: store.folder,
        total: store.count,
        processed: store.processed_count,
        folders,
        songs,
    })
}

fn map_song(song: &app_core::Song, queue_entry: Option<&app_core::QueuedStatus>) -> SongView {
    let (status, analysis_percent, analysis_error) = if song.is_analyzed {
        (SongStatus::Ready, None, None)
    } else {
        queue_entry
            .map(queue_status)
            .unwrap_or((SongStatus::Unanalyzed, None, None))
    };

    SongView {
        id: song.file_hash.clone(),
        path: song.path.to_string_lossy().into_owned(),
        title: song.title.clone(),
        artist: song.artist.clone(),
        album: song.album.clone(),
        album_art: song
            .album_art_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        duration_ms: (song.duration_secs.max(0.0) * 1000.0).round() as u64,
        status,
        analysis_percent,
        analysis_error,
    }
}

/// Maps one typed `QueuedStatus` onto the UI-facing status.
fn queue_status(entry: &app_core::QueuedStatus) -> (SongStatus, Option<u8>, Option<String>) {
    match entry {
        app_core::QueuedStatus::Queued => (SongStatus::Queued, None, None),
        app_core::QueuedStatus::Analyzing(percent) => {
            (SongStatus::Analyzing, Some((*percent).min(100) as u8), None)
        }
        app_core::QueuedStatus::Failed(message) => {
            (SongStatus::Failed, None, Some(message.clone()))
        }
    }
}

/// Local folders currently configured as the library source.
///
/// `Folder` is the shape older configs use; both variants scan into the same
/// songs table, so callers only need the path list.
fn configured_folders_from(config: &app_core::AppConfig) -> Vec<PathBuf> {
    match config.library_source.as_ref() {
        Some(app_core::LibrarySource::Folder { path }) => vec![path.clone()],
        Some(app_core::LibrarySource::Folders { paths }) => paths.clone(),
        _ => Vec::new(),
    }
}

fn configured_folders() -> Vec<PathBuf> {
    configured_folders_from(&app_core::AppConfig::load())
}

/// Writes the folder list as the active source. An empty list clears the
/// source instead of leaving a stale one behind.
fn save_folders(folders: Vec<PathBuf>) {
    let mut config = app_core::AppConfig::load();
    config.library_source = if folders.is_empty() {
        None
    } else {
        Some(app_core::LibrarySource::Folders { paths: folders })
    };
    config.save();
}

/// Case- and separator-insensitive key used to compare configured roots and
/// song paths without canonicalizing every row.
fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn path_within_folder(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Counts each loaded song under the first configured folder that contains it.
/// The scan rejects overlapping roots, and "first wins" keeps the counts of a
/// hand-edited config from double-counting a song.
fn folder_counts(folders: &[PathBuf], songs: &[app_core::Song]) -> Vec<usize> {
    let roots: Vec<String> = folders.iter().map(|folder| path_key(folder)).collect();
    let mut counts = vec![0; roots.len()];
    for song in songs {
        let key = path_key(&song.path);
        if let Some(position) = roots.iter().position(|root| path_within_folder(&key, root)) {
            counts[position] += 1;
        }
    }
    counts
}

/// Adds a local folder to the library and rescans every configured folder.
///
/// The scan itself runs on an `app-core` thread; poll [`library_view`] for rows.
pub fn add_library_folder(path: &Path) -> Result<(), String> {
    ensure_library()?;

    if !path.is_dir() {
        return Err(format!("{} 不是文件夹", path.display()));
    }

    let path = std::path::absolute(path).map_err(|error| format!("无法解析文件夹路径: {error}"))?;
    let key = path_key(&path);
    let mut folders = configured_folders();

    if folders.iter().any(|folder| path_key(folder) == key) {
        return Err("该文件夹已经在列表中".to_string());
    }
    if let Some(existing) = folders.iter().find(|folder| {
        let other = path_key(folder);
        path_within_folder(&key, &other) || path_within_folder(&other, &key)
    }) {
        return Err(format!("该文件夹与已有的 {} 重叠", existing.display()));
    }

    folders.push(path);
    save_folders(folders);
    app_core::start_scan();
    Ok(())
}

/// Removes one configured folder and rescans what remains.
///
/// Removing the last folder clears the library table instead of leaving its
/// songs visible under an empty source.
pub fn remove_library_folder(path: &Path) -> Result<(), String> {
    ensure_library()?;

    let key = path_key(path);
    let mut folders = configured_folders();
    let before = folders.len();
    folders.retain(|folder| path_key(folder) != key);
    if folders.len() == before {
        return Ok(());
    }

    save_folders(folders.clone());
    if folders.is_empty() {
        app_core::clear_library();
    } else {
        app_core::start_scan();
    }
    Ok(())
}

/// Rescans every configured folder without changing the list.
pub fn rescan_library() -> Result<(), String> {
    ensure_library()?;

    let folders = configured_folders();
    if folders.is_empty() {
        return Err("还没有添加音乐文件夹".to_string());
    }

    // Rewrite a legacy single-folder config under the list-shaped variant.
    save_folders(folders);
    app_core::start_scan();
    Ok(())
}

// ─── Cache ───────────────────────────────────────────────────────────

/// Disk usage shown by the settings cache panel. `songs_bytes` covers the
/// per-song cache (lyrics, covers, transcripts, stems), `models_bytes` the
/// downloaded analyzer models, and `clearable_videos_bytes` only the redundant
/// video versions `clear_video_cache` removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStatsView {
    pub songs_bytes: u64,
    pub lyrics_files: usize,
    pub lyrics_bytes: u64,
    pub videos_bytes: u64,
    pub models_bytes: u64,
    pub clearable_videos_bytes: u64,
}

/// Measures every cache root. Walks the cache/model directories, so call it on
/// a worker thread.
pub fn cache_stats() -> CacheStatsView {
    let stats = app_core::CacheStats::calculate();
    let (lyrics_files, lyrics_bytes) = lyrics_cache_stats();
    CacheStatsView {
        songs_bytes: stats.songs_bytes,
        lyrics_files,
        lyrics_bytes,
        videos_bytes: stats.videos_bytes,
        models_bytes: stats.models_bytes,
        clearable_videos_bytes: stats.clearable_videos_bytes,
    }
}

fn lyrics_cache_stats() -> (usize, u64) {
    let dir = app_core::CacheDir::new().path;
    let mut files = 0;
    let mut bytes = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.ends_with("_lyrics.json") {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            files += 1;
            bytes += metadata.len();
        }
    }
    (files, bytes)
}

/// Deletes only the cached lyrics files, leaving analysis results, covers and
/// the source audio alone. A later scan re-imports sidecar `.lrc`/`.elrc`
/// lyrics, which is the cheap way to pick up an encoding or text fix.
pub fn clear_lyrics_cache() -> Result<usize, String> {
    let dir = app_core::CacheDir::new().path;
    let entries =
        std::fs::read_dir(dir).map_err(|error| format!("读取歌词缓存目录失败: {error}"))?;
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_lyrics = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("_lyrics.json"));
        if is_lyrics && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Deletes every analyzed song's cache and marks it unanalyzed, so the next
/// analysis pass can rebuild it. Covers and the original audio stay untouched.
pub fn clear_song_cache() -> Result<usize, String> {
    ensure_library()?;
    if app_core::SongsStore::load_all().analysis_busy_count > 0 {
        return Err("有歌曲正在分析，请等待分析结束后再清理".to_string());
    }
    app_core::delete_cache(app_core::SongTarget::Filter {
        filters: app_core::LibraryMenuFilters::default(),
    })
}

/// Drops the redundant video versions kept by the video cache.
pub fn clear_video_cache() {
    app_core::clear_videos();
}

/// Deletes the downloaded analyzer models; the next analysis downloads them
/// again. Refused while analysis is running so a worker never loses a model.
pub fn clear_model_cache() -> Result<(), String> {
    ensure_library()?;
    if app_core::SongsStore::load_all().analysis_busy_count > 0 {
        return Err("有歌曲正在分析，请等待分析结束后再清理".to_string());
    }
    app_core::clear_models();
    Ok(())
}

// ─── Lyrics ──────────────────────────────────────────────────────────

/// Loads the timed transcript written by the analyzer, falling back to the
/// cached line-level lyrics file. Must run on a worker thread.
pub fn lyrics_for_song(file_hash: &str) -> Result<Vec<LyricSegment>, String> {
    ensure_library()?;

    if let Ok(transcript) = app_core::load_transcript(file_hash)
        && let Some(segments) = transcript
            .get("segments")
            .and_then(Value::as_array)
            .filter(|segments| !segments.is_empty())
    {
        let parsed: Vec<LyricSegment> = segments.iter().filter_map(parse_segment).collect();
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    Ok(load_line_lyrics(file_hash))
}

fn parse_segment(value: &Value) -> Option<LyricSegment> {
    let text = value
        .get("text")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if text.is_empty() {
        return None;
    }
    let start_ms = seconds_to_ms(value.get("start"));
    let end_ms = seconds_to_ms(value.get("end")).max(start_ms);
    let words = value
        .get("words")
        .and_then(Value::as_array)
        .map(|words| words.iter().filter_map(parse_word).collect())
        .unwrap_or_default();

    Some(LyricSegment {
        text,
        start_ms,
        end_ms,
        words,
    })
}

fn parse_word(value: &Value) -> Option<LyricWord> {
    let text = value.get("word").and_then(Value::as_str)?.to_string();
    if text.is_empty() {
        return None;
    }
    let start_ms = seconds_to_ms(value.get("start"));
    let reading = value
        .get("reading")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reading| !reading.is_empty())
        .map(str::to_string);
    Some(LyricWord {
        text,
        start_ms,
        end_ms: seconds_to_ms(value.get("end")).max(start_ms),
        reading,
    })
}

fn seconds_to_ms(value: Option<&Value>) -> u32 {
    let seconds = value.and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
    (seconds * 1000.0).round().min(u32::MAX as f64) as u32
}

fn load_line_lyrics(file_hash: &str) -> Vec<LyricSegment> {
    let Some(file) = app_core::load_lyrics_file(file_hash) else {
        return Vec::new();
    };
    let windows = file.windows;

    file.lines
        .into_iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let text = line.trim().to_string();
            if text.is_empty() {
                return None;
            }
            let window = windows.as_ref().and_then(|windows| windows.get(index));
            let start_ms = window
                .map(|window| (window.start.max(0.0) * 1000.0).round() as u32)
                .unwrap_or(0);
            let end_ms = window
                .map(|window| (window.end.max(0.0) * 1000.0).round() as u32)
                .unwrap_or(start_ms);

            Some(LyricSegment {
                text: text.clone(),
                start_ms,
                end_ms: end_ms.max(start_ms),
                words: split_words(&text, start_ms, end_ms.max(start_ms)),
            })
        })
        .collect()
}

fn split_words(text: &str, start_ms: u32, end_ms: u32) -> Vec<LyricWord> {
    let tokens: Vec<String> = if text.chars().any(char::is_whitespace) {
        text.split_whitespace().map(str::to_string).collect()
    } else {
        text.chars().map(|symbol| symbol.to_string()).collect()
    };
    if tokens.is_empty() {
        return Vec::new();
    }

    let count = tokens.len() as u32;
    let span = end_ms.saturating_sub(start_ms);
    tokens
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let index = index as u32;
            LyricWord {
                text,
                start_ms: start_ms + span * index / count,
                end_ms: start_ms + span * (index + 1) / count,
                reading: None,
            }
        })
        .collect()
}

// ─── Analysis ────────────────────────────────────────────────────────

/// Queues the given song hashes for stem separation + transcription.
pub fn enqueue_song(file_hash: &str) -> Result<(), String> {
    ensure_library()?;
    app_core::enqueue(app_core::SongTarget::Hashes {
        hashes: vec![file_hash.to_string()],
    })
    .map(|_| ())
}

/// Resolves the stems produced by analysis. Must run on a worker thread.
pub fn audio_paths(file_hash: &str) -> Result<AudioPathsView, String> {
    ensure_library()?;
    let paths = app_core::get_audio_paths(file_hash);
    Ok(AudioPathsView {
        instrumental: paths.instrumental,
        vocals: paths.vocals,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    use kba_core::{RecordingSidecar, TakeId};

    fn test_song(is_analyzed: bool) -> app_core::Song {
        app_core::Song {
            path: PathBuf::from("song.mp3"),
            file_hash: "hash".to_string(),
            title: "Title".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            genre: None,
            duration_secs: 1.5,
            album_art_path: None,
            is_analyzed,
            language: None,
            transcript_source: None,
            key: None,
            override_key: None,
            tempo: 1.0,
            key_offset: 0,
            is_video: false,
            usdx: None,
            origin: app_core::SongOrigin::LocalFile,
            no_stems: false,
        }
    }

    #[test]
    fn queue_entries_map_to_ui_statuses() {
        assert_eq!(
            queue_status(&app_core::QueuedStatus::Queued),
            (SongStatus::Queued, None, None)
        );
        // Percent is clamped to the 0..=100 range the UI renders.
        for (raw, expected) in [(0usize, 0u8), (42, 42), (100, 100), (250, 100)] {
            assert_eq!(
                queue_status(&app_core::QueuedStatus::Analyzing(raw)),
                (SongStatus::Analyzing, Some(expected), None)
            );
        }
        assert_eq!(
            queue_status(&app_core::QueuedStatus::Failed("boom".to_string())),
            (SongStatus::Failed, None, Some("boom".to_string()))
        );
    }

    #[test]
    fn song_mapping_prefers_ready_and_falls_back_to_queue() {
        // `is_analyzed` wins over any queue entry.
        let ready = map_song(
            &test_song(true),
            Some(&app_core::QueuedStatus::Analyzing(42)),
        );
        assert_eq!(
            (ready.status, ready.analysis_percent, ready.analysis_error),
            (SongStatus::Ready, None, None)
        );

        // No queue entry for an unanalyzed song.
        let unanalyzed = map_song(&test_song(false), None);
        assert_eq!(
            (
                unanalyzed.status,
                unanalyzed.analysis_percent,
                unanalyzed.analysis_error
            ),
            (SongStatus::Unanalyzed, None, None)
        );

        let queued = map_song(&test_song(false), Some(&app_core::QueuedStatus::Queued));
        assert_eq!(
            (
                queued.status,
                queued.analysis_percent,
                queued.analysis_error
            ),
            (SongStatus::Queued, None, None)
        );
    }

    #[test]
    fn folder_counts_assign_songs_to_their_root() {
        let folders = vec![
            PathBuf::from("D:/Music/Album A"),
            PathBuf::from("D:/Music/Album B"),
        ];
        let mut first = test_song(false);
        first.path = PathBuf::from("D:/Music/Album A/one.mp3");
        let mut second = test_song(false);
        second.path = PathBuf::from("D:/music/album a/two.flac");
        let mut third = test_song(false);
        third.path = PathBuf::from("D:/Music/Album B/three.wav");

        assert_eq!(folder_counts(&folders, &[first, second, third]), vec![2, 1]);
    }

    #[test]
    fn folder_prefixes_do_not_swallow_sibling_names() {
        assert!(path_within_folder("d:\\music\\a", "d:\\music"));
        assert!(path_within_folder("d:\\music", "d:\\music"));
        assert!(!path_within_folder("d:\\music2", "d:\\music"));
        assert_eq!(
            path_key(Path::new("D:/Music/Album A/")),
            "d:\\music\\album a"
        );
    }

    #[test]
    fn playlist_store_roundtrips_through_json_file() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kba-bridge-playlist-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("playlists.json");
        let file = PlaylistFile {
            playlists: vec![PlaylistStore {
                id: "pl-test".to_string(),
                name: "测试列表".to_string(),
                song_ids: vec!["song-a".to_string(), "song-b".to_string()],
            }],
        };

        json_file::write(&path, &file).unwrap();
        let loaded: PlaylistFile = json_file::read(&path).unwrap().expect("file should exist");
        let views = map_playlists(loaded);

        assert_eq!(
            views,
            vec![PlaylistView {
                id: "pl-test".to_string(),
                name: "测试列表".to_string(),
                song_ids: vec!["song-a".to_string(), "song-b".to_string()],
            }]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn take_record(profile: &str) -> TakeRecord {
        TakeRecord {
            id: TakeId::new("take-01").expect("valid take id"),
            sidecar: RecordingSidecar {
                song_id: "abcdefgh-test-song".to_string(),
                profile: profile.to_string(),
                title: "测试作品".to_string(),
                artist: "KBA".to_string(),
                start_ms: 1_200,
                duration_ms: 3_400,
                sample_rate: 48_000,
                points: 880,
                max_points: 1_000,
                scoring_version: 2,
                key_shift: -2,
                wav: "take-01.wav".to_string(),
                flac: None,
                vocal: None,
                created_unix_ms: 1_700_000_000_000,
            },
            wav_path: PathBuf::from("/kba/recordings/take-01.wav"),
            flac_path: None,
            vocal_path: None,
        }
    }

    #[test]
    fn shared_sidecar_take_record_maps_through_recording_view() {
        let mut record = take_record("");
        record.flac_path = Some(PathBuf::from("/kba/recordings/take-01.flac"));
        record.vocal_path = Some(PathBuf::from("/kba/recordings/take-01_vocal.wav"));

        // An empty profile stands for sidecars written before profiles.
        let view = view_from_take(record);
        assert_eq!(view.id, "take-01");
        assert_eq!(view.song_id, "abcdefgh-test-song");
        assert_eq!(view.profile, "我");
        assert_eq!(view.title, "测试作品");
        assert_eq!(view.artist, "KBA");
        assert_eq!(view.start_ms, 1_200);
        assert_eq!(view.duration_ms, 3_400);
        assert_eq!(view.created_unix_ms, 1_700_000_000_000);
        assert_eq!(view.points, 880);
        assert_eq!(view.max_points, 1_000);
        assert_eq!(view.scoring_version, 2);
        assert_eq!(view.key_shift, -2);
        assert_eq!(view.wav_path, "/kba/recordings/take-01.wav");
        assert_eq!(
            view.flac_path.as_deref(),
            Some("/kba/recordings/take-01.flac")
        );
        assert_eq!(
            view.vocal_path.as_deref(),
            Some("/kba/recordings/take-01_vocal.wav")
        );

        // A real profile is kept and missing optional media stays None.
        let view = view_from_take(take_record("tester"));
        assert_eq!(view.profile, "tester");
        assert!(view.flac_path.is_none());
        assert!(view.vocal_path.is_none());
    }

    #[test]
    fn take_errors_map_to_chinese_messages() {
        let action = "无法写入作品";

        assert_eq!(
            take_error_message(TakeError::InvalidTitle("empty"), action),
            "名称不能为空"
        );
        assert_eq!(
            take_error_message(TakeError::InvalidTitle("too long"), action),
            "名称过长"
        );
        assert_eq!(
            take_error_message(TakeError::NotFound("take-01".to_string()), action),
            "作品不存在"
        );

        let message = take_error_message(
            TakeError::ExportTargetExists(PathBuf::from("/out/take-01.wav")),
            action,
        );
        assert!(message.starts_with("导出目标已存在"), "{message}");
        assert!(message.contains("take-01.wav"), "{message}");

        let message =
            take_error_message(TakeError::MissingVocalStem("take-01".to_string()), action);
        assert!(message.contains("干声"), "{message}");

        let message =
            take_error_message(TakeError::Io(std::io::Error::other("denied")), "导出失败");
        assert!(message.starts_with("导出失败"), "{message}");
        assert!(message.contains("denied"), "{message}");
    }
}
