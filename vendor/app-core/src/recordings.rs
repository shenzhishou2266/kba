use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

const MAX_RECORDING_BYTES: usize = 512 * 1024 * 1024;

static RECORDINGS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingMetadata {
    pub song_hash: String,
    pub title: String,
    pub artist: String,
    pub profile: Option<String>,
    pub score: u32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Recording {
    pub id: String,
    pub path: PathBuf,
    pub song_hash: String,
    pub title: String,
    pub artist: String,
    pub profile: Option<String>,
    pub score: u32,
    pub duration_ms: u64,
    /// Milliseconds since the Unix epoch.
    pub created_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RecordingsStore {
    #[serde(default)]
    recordings: Vec<Recording>,
}

impl RecordingsStore {
    fn load() -> Self {
        let path = index_path();
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), String> {
        let path = index_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("failed creating recordings directory: {error}"))?;
        }
        let temporary = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| format!("failed serializing recordings: {error}"))?;
        std::fs::write(&temporary, json)
            .map_err(|error| format!("failed writing recordings index: {error}"))?;
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&temporary, &path)
            .map_err(|error| format!("failed replacing recordings index: {error}"))
    }
}

pub fn recordings_dir() -> PathBuf {
    crate::cache::nightingale_dir().join("recordings")
}

fn index_path() -> PathBuf {
    recordings_dir().join("recordings.json")
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn validate_wav(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 12 {
        return Err("recording is too small to be a WAV file".to_string());
    }
    if bytes.len() > MAX_RECORDING_BYTES {
        return Err("recording is too large".to_string());
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("recording is not a WAV file".to_string());
    }
    Ok(())
}

fn make_id(created_at: u64) -> String {
    format!("{created_at}-{:08x}", rand::random::<u32>())
}

pub fn save_recording(metadata: RecordingMetadata, bytes: &[u8]) -> Result<Recording, String> {
    validate_wav(bytes)?;
    let _guard = RECORDINGS_LOCK
        .lock()
        .map_err(|_| "recordings storage is unavailable".to_string())?;

    let directory = recordings_dir();
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("failed creating recordings directory: {error}"))?;
    let directory = std::path::absolute(&directory)
        .map_err(|error| format!("failed resolving recordings directory: {error}"))?;

    let created_at = now_millis();
    let id = make_id(created_at);
    let path = directory.join(format!("{id}.wav"));
    let temporary = path.with_extension("wav.part");
    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("failed writing recording: {error}"))?;
    std::fs::rename(&temporary, &path)
        .map_err(|error| format!("failed finalizing recording: {error}"))?;

    let recording = Recording {
        id,
        path,
        song_hash: metadata.song_hash,
        title: metadata.title,
        artist: metadata.artist,
        profile: metadata.profile,
        score: metadata.score,
        duration_ms: metadata.duration_ms,
        created_at,
    };

    let mut store = RecordingsStore::load();
    store.recordings.push(recording.clone());
    store.save()?;
    Ok(recording)
}

pub fn load_recordings() -> Vec<Recording> {
    let Ok(_guard) = RECORDINGS_LOCK.lock() else {
        return Vec::new();
    };
    let mut recordings = RecordingsStore::load().recordings;
    recordings.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    recordings
}

pub fn delete_recording(id: &str) -> Result<(), String> {
    let _guard = RECORDINGS_LOCK
        .lock()
        .map_err(|_| "recordings storage is unavailable".to_string())?;
    let mut store = RecordingsStore::load();
    let Some(index) = store.recordings.iter().position(|item| item.id == id) else {
        return Ok(());
    };
    let recording = store.recordings.remove(index);
    let _ = std::fs::remove_file(recording.path);
    store.save()
}
