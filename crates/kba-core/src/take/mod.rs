//! The on-disk take store.
//!
//! A saved take is a group of files sharing one base name inside the recordings
//! directory: `{id}.wav`, optionally `{id}.flac` and `{id}_vocal.wav`, and the
//! authoritative `{id}.json` sidecar. This module owns that naming contract and
//! every filesystem operation on it. It is synchronous and has no global state;
//! callers inject the recordings root once through [`TakeStore::new`].
//!
//! The sidecar's relative file names are the source of truth. Absolute paths
//! only appear on [`TakeRecord`] as a resolved projection for the caller.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::RecordingSidecar;

/// Longest accepted take id, in characters. Generated ids stay far below it.
pub const MAX_ID_CHARS: usize = 128;

/// Longest accepted display title, in characters.
pub const MAX_TITLE_CHARS: usize = 120;

/// How many ids commit tries before giving up.
const MAX_ID_ATTEMPTS: u32 = 1_000;

/// A validated take id, safe to use as a portable file name.
///
/// Only `[A-Za-z0-9_-]` is accepted, and Windows device names (`CON`, `NUL`,
/// `COM1`, ...) are rejected case-insensitively.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TakeId(String);

impl TakeId {
    /// Validates `value` as a take id.
    pub fn new(value: &str) -> Result<Self, TakeError> {
        Self::validate(value)?;
        Ok(Self(value.to_owned()))
    }

    fn validate(value: &str) -> Result<(), TakeError> {
        let portable = !value.is_empty()
            && value.chars().count() <= MAX_ID_CHARS
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if !portable || is_reserved_name(&value.to_ascii_uppercase()) {
            return Err(TakeError::InvalidId(value.to_owned()));
        }
        Ok(())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for TakeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for TakeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for TakeId {
    type Error = TakeError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl FromStr for TakeId {
    type Err = TakeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

fn is_reserved_name(upper: &str) -> bool {
    if matches!(upper, "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

/// The media a caller has already rendered and wants to turn into a take.
///
/// The store only names it, moves it next to the sidecar and commits; mixing
/// and encoding stay in the audio crate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StagedMedia {
    pub wav: PathBuf,
    pub flac: Option<PathBuf>,
    pub vocal: Option<PathBuf>,
}

impl StagedMedia {
    pub fn new(wav: impl Into<PathBuf>) -> Self {
        Self {
            wav: wav.into(),
            flac: None,
            vocal: None,
        }
    }

    pub fn with_flac(mut self, flac: impl Into<PathBuf>) -> Self {
        self.flac = Some(flac.into());
        self
    }

    pub fn with_vocal(mut self, vocal: impl Into<PathBuf>) -> Self {
        self.vocal = Some(vocal.into());
        self
    }
}

/// Metadata for one take plus the timestamp used in its id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeDraft {
    pub song_id: String,
    pub profile: String,
    pub title: String,
    pub artist: String,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub points: u32,
    pub max_points: u32,
    pub scoring_version: u32,
    pub key_shift: i32,
    /// Milliseconds since the Unix epoch. Zero asks the store for `now`.
    pub created_unix_ms: u64,
}

/// One take resolved against the store's root, the in-memory projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeRecord {
    pub id: TakeId,
    pub sidecar: RecordingSidecar,
    /// Absolute path of the mixed WAV; guaranteed to exist when produced by
    /// [`TakeStore`].
    pub wav_path: PathBuf,
    /// Absolute path of the FLAC, present only when the file exists.
    pub flac_path: Option<PathBuf>,
    /// Absolute path of the dry vocal, present only when the file exists.
    pub vocal_path: Option<PathBuf>,
}

/// One file that could not be removed during [`TakeStore::delete`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteFailure {
    pub path: PathBuf,
    pub error: String,
}

/// What [`TakeStore::delete`] managed to remove.
///
/// A non-empty `failed` means the sidecar was kept so the delete can be
/// retried; `missing` is success, not an error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub removed: Vec<PathBuf>,
    pub missing: Vec<PathBuf>,
    pub failed: Vec<DeleteFailure>,
}

/// Mechanism failures. User-facing wording belongs to the bridge or app.
#[derive(Debug)]
pub enum TakeError {
    /// The staged WAV does not exist.
    MissingWav(PathBuf),
    /// A staged optional media file that was passed does not exist.
    MissingMedia(PathBuf),
    /// The sidecar is unreadable as JSON or semantically invalid.
    CorruptSidecar(String),
    /// A relative sidecar name points outside the recordings root.
    PathOutsideRoot(PathBuf),
    /// No free id was found, or committing would replace an existing take.
    AlreadyExists(String),
    /// The id is not a portable file name.
    InvalidId(String),
    /// A title is empty after trimming or longer than [`MAX_TITLE_CHARS`].
    InvalidTitle(&'static str),
    /// No sidecar exists for this id.
    NotFound(String),
    /// Export would replace an existing target without `overwrite`.
    ExportTargetExists(PathBuf),
    /// Export source and target resolve to the same file.
    SourceEqualsTarget,
    /// The take has no dry vocal stem, or the named file is gone.
    MissingVocalStem(String),
    /// Filesystem or serialization failure.
    Io(io::Error),
}

impl fmt::Display for TakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingWav(path) => {
                write!(formatter, "staged WAV is missing: {}", path.display())
            }
            Self::MissingMedia(path) => {
                write!(formatter, "staged media is missing: {}", path.display())
            }
            Self::CorruptSidecar(id) => write!(formatter, "take sidecar is corrupt: {id}"),
            Self::PathOutsideRoot(path) => {
                write!(
                    formatter,
                    "path escapes the recordings root: {}",
                    path.display()
                )
            }
            Self::AlreadyExists(id) => write!(formatter, "take already exists: {id}"),
            Self::InvalidId(id) => write!(formatter, "invalid take id: {id:?}"),
            Self::InvalidTitle(reason) => write!(formatter, "invalid title: {reason}"),
            Self::NotFound(id) => write!(formatter, "take not found: {id}"),
            Self::ExportTargetExists(path) => {
                write!(
                    formatter,
                    "export target already exists: {}",
                    path.display()
                )
            }
            Self::SourceEqualsTarget => {
                formatter.write_str("export source and target are the same file")
            }
            Self::MissingVocalStem(id) => {
                write!(formatter, "take has no dry vocal stem: {id}")
            }
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for TakeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for TakeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Store for takes under one recordings directory.
#[derive(Clone, Debug)]
pub struct TakeStore {
    root: PathBuf,
}

impl TakeStore {
    /// Creates a store rooted at `root`; the directory is created on first
    /// commit, never here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let root = std::path::absolute(&root).unwrap_or(root);
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Commits one rendered take.
    ///
    /// The WAV is required; FLAC and dry vocal are optional. The store picks a
    /// free readable id, renames the staged media to their final names, and
    /// writes the sidecar last as the commit point. If committing fails, the
    /// media it moved is restored (or removed when restoring fails).
    pub fn commit(&self, draft: &TakeDraft, staged: &StagedMedia) -> Result<TakeRecord, TakeError> {
        if !staged.wav.is_file() {
            return Err(TakeError::MissingWav(staged.wav.clone()));
        }
        for optional in [staged.flac.as_deref(), staged.vocal.as_deref()]
            .into_iter()
            .flatten()
        {
            if !optional.is_file() {
                return Err(TakeError::MissingMedia(optional.to_path_buf()));
            }
        }

        fs::create_dir_all(&self.root)?;
        let created_unix_ms = if draft.created_unix_ms == 0 {
            now_unix_ms()
        } else {
            draft.created_unix_ms
        };
        let (id, paths) = self.allocate(&draft.song_id, created_unix_ms)?;

        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let moves = [
            (Some(staged.wav.as_path()), paths.wav.as_path()),
            (staged.flac.as_deref(), paths.flac.as_path()),
            (staged.vocal.as_deref(), paths.vocal.as_path()),
        ];
        for (from, to) in moves {
            let Some(from) = from else {
                continue;
            };
            if let Err(error) = fs::rename(from, to) {
                restore_moved(moved);
                return Err(error.into());
            }
            moved.push((to.to_path_buf(), from.to_path_buf()));
        }

        let sidecar = RecordingSidecar {
            song_id: draft.song_id.clone(),
            profile: draft.profile.clone(),
            title: draft.title.clone(),
            artist: draft.artist.clone(),
            start_ms: draft.start_ms,
            duration_ms: draft.duration_ms,
            sample_rate: draft.sample_rate,
            points: draft.points,
            max_points: draft.max_points,
            scoring_version: draft.scoring_version,
            key_shift: draft.key_shift,
            wav: file_name_of(&paths.wav),
            flac: staged.flac.as_ref().map(|_| file_name_of(&paths.flac)),
            vocal: staged.vocal.as_ref().map(|_| file_name_of(&paths.vocal)),
            created_unix_ms,
        };

        if let Err(error) = write_json_atomic(&paths.json, &sidecar) {
            restore_moved(moved);
            return Err(error);
        }

        Ok(TakeRecord {
            id,
            sidecar,
            wav_path: paths.wav,
            flac_path: staged.flac.as_ref().map(|_| paths.flac.clone()),
            vocal_path: staged.vocal.as_ref().map(|_| paths.vocal.clone()),
        })
    }

    /// Lists every readable top-level take, newest first.
    ///
    /// Corrupt sidecars, invalid ids and takes whose WAV is gone are skipped
    /// rather than panicking. Nested directories are never scanned.
    pub fn list(&self) -> Vec<TakeRecord> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };

        // One scan doubles as the existence index for every take's media, so
        // listing N takes costs no per-file `stat` calls. Only direct children
        // are indexed; the set lives for this call only, so a later rename is
        // picked up by the next `list`.
        let mut files: HashSet<OsString> = HashSet::new();
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let is_json = Path::new(&name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
            files.insert(name.clone());
            if !is_json {
                continue;
            }
            let Some(stem) = Path::new(&name).file_stem().and_then(OsStr::to_str) else {
                continue;
            };
            let Ok(id) = TakeId::new(stem) else {
                continue;
            };
            candidates.push(id);
        }

        let mut records = Vec::new();
        for id in candidates {
            let Ok(sidecar) = self.read_sidecar(&id) else {
                continue;
            };
            let exists = |path: &Path| path.file_name().is_some_and(|name| files.contains(name));
            let Ok(record) = self.record_from_sidecar_with(&id, sidecar, exists) else {
                continue;
            };
            records.push(record);
        }

        records.sort_by(|left, right| {
            right
                .sidecar
                .created_unix_ms
                .cmp(&left.sidecar.created_unix_ms)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        records
    }

    /// Reads one take, requiring an existing sidecar and WAV.
    pub fn get(&self, id: &str) -> Result<TakeRecord, TakeError> {
        let id = TakeId::new(id)?;
        let sidecar = self.read_sidecar(&id)?;
        self.record_from_sidecar(&id, sidecar)
    }

    /// Changes only the display title, rewriting the sidecar atomically.
    ///
    /// Unknown JSON fields are preserved, the id and every media name stay
    /// untouched, and the title is trimmed before validation.
    pub fn rename(&self, id: &str, title: &str) -> Result<TakeRecord, TakeError> {
        let id = TakeId::new(id)?;
        let title = normalized_title(title)?;
        let path = self.sidecar_path(&id);

        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(TakeError::NotFound(id.as_str().to_owned()));
            }
            Err(error) => return Err(error.into()),
        };
        let corrupt = || TakeError::CorruptSidecar(id.as_str().to_owned());
        let mut value: Value = serde_json::from_str(&text).map_err(|_| corrupt())?;
        let mut sidecar: RecordingSidecar =
            serde_json::from_value(value.clone()).map_err(|_| corrupt())?;
        sidecar.title = title.to_owned();
        let record = self.record_from_sidecar(&id, sidecar)?;

        let Some(object) = value.as_object_mut() else {
            return Err(corrupt());
        };
        object.insert("title".to_owned(), Value::String(title.to_owned()));
        write_json_atomic(&path, &value)?;
        Ok(record)
    }

    /// Deletes a take in order: FLAC/vocal, then WAV, then the sidecar.
    ///
    /// A missing file counts as already deleted. Any other media failure keeps
    /// the sidecar so the delete can be retried and is reported in the outcome.
    pub fn delete(&self, id: &str) -> Result<DeleteOutcome, TakeError> {
        let id = TakeId::new(id)?;
        let sidecar_path = self.sidecar_path(&id);
        let sidecar = match fs::read_to_string(&sidecar_path) {
            Ok(text) => Some(
                serde_json::from_str::<RecordingSidecar>(&text)
                    .map_err(|_| TakeError::CorruptSidecar(id.as_str().to_owned()))?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };

        let mut outcome = DeleteOutcome::default();
        let Some(sidecar) = sidecar else {
            outcome.missing.push(sidecar_path);
            return Ok(outcome);
        };

        let mut files = Vec::new();
        for name in [sidecar.flac.as_deref(), sidecar.vocal.as_deref()]
            .into_iter()
            .flatten()
        {
            if name.trim().is_empty() {
                continue;
            }
            let path = self.resolve_media(name)?;
            if !files.contains(&path) {
                files.push(path);
            }
        }
        if !sidecar.wav.trim().is_empty() {
            let path = self.resolve_media(&sidecar.wav)?;
            if !files.contains(&path) {
                files.push(path);
            }
        }

        for path in files {
            match fs::remove_file(&path) {
                Ok(()) => outcome.removed.push(path),
                Err(error) if error.kind() == io::ErrorKind::NotFound => outcome.missing.push(path),
                Err(error) => outcome.failed.push(DeleteFailure {
                    path,
                    error: error.to_string(),
                }),
            }
        }

        if outcome.failed.is_empty() {
            match fs::remove_file(&sidecar_path) {
                Ok(()) => outcome.removed.push(sidecar_path),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    outcome.missing.push(sidecar_path);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(outcome)
    }

    /// Copies the take's WAV to `target` without transcoding.
    ///
    /// An existing target is refused unless `overwrite` is set. The copy goes
    /// to a temporary file in the target directory and is renamed into place,
    /// so a partial file never appears under the final name.
    pub fn export(&self, id: &str, target: &Path, overwrite: bool) -> Result<(), TakeError> {
        let record = self.get(id)?;
        let source = record.wav_path.as_path();
        let target = std::path::absolute(target)?;

        if target.exists() {
            if fs::canonicalize(source)? == fs::canonicalize(&target)? {
                return Err(TakeError::SourceEqualsTarget);
            }
            if !overwrite {
                return Err(TakeError::ExportTargetExists(target));
            }
        }

        let parent = target.parent().ok_or_else(|| {
            TakeError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "export target has no parent directory",
            ))
        })?;
        let (temporary, mut file) = create_temp_file(parent)?;

        let copied = (|| -> io::Result<()> {
            let mut source_file = File::open(source)?;
            io::copy(&mut source_file, &mut file)?;
            file.sync_all()
        })();
        if let Err(error) = copied {
            drop(file);
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        drop(file);

        if let Err(error) = fs::rename(&temporary, &target) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        Ok(())
    }

    /// Resolves the take and its dry vocal stem for a remix.
    ///
    /// Backup and guide stems are intentionally out of scope.
    pub fn remix_source(&self, id: &str) -> Result<(TakeRecord, PathBuf), TakeError> {
        let record = self.get(id)?;
        let vocal = record
            .vocal_path
            .clone()
            .filter(|path| path.is_file())
            .ok_or_else(|| TakeError::MissingVocalStem(record.id.as_str().to_owned()))?;
        Ok((record, vocal))
    }

    fn sidecar_path(&self, id: &TakeId) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn final_paths(&self, id: &TakeId) -> FinalPaths {
        FinalPaths {
            wav: self.root.join(format!("{id}.wav")),
            flac: self.root.join(format!("{id}.flac")),
            vocal: self.root.join(format!("{id}_vocal.wav")),
            json: self.sidecar_path(id),
        }
    }

    /// An id is free when none of the names it could ever use exist.
    fn id_is_free(&self, id: &TakeId) -> bool {
        let paths = self.final_paths(id);
        !paths.wav.exists() && !paths.flac.exists() && !paths.vocal.exists() && !paths.json.exists()
    }

    fn allocate(&self, song_id: &str, stamp: u64) -> Result<(TakeId, FinalPaths), TakeError> {
        for attempt in 0..MAX_ID_ATTEMPTS {
            let id = candidate_id(stamp, song_id, attempt);
            if self.id_is_free(&id) {
                let paths = self.final_paths(&id);
                return Ok((id, paths));
            }
        }
        Err(TakeError::AlreadyExists(
            candidate_id(stamp, song_id, 0).into_string(),
        ))
    }

    fn read_sidecar(&self, id: &TakeId) -> Result<RecordingSidecar, TakeError> {
        let path = self.sidecar_path(id);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(TakeError::NotFound(id.as_str().to_owned()));
            }
            Err(error) => return Err(error.into()),
        };
        serde_json::from_str(&text).map_err(|_| TakeError::CorruptSidecar(id.as_str().to_owned()))
    }

    fn record_from_sidecar(
        &self,
        id: &TakeId,
        sidecar: RecordingSidecar,
    ) -> Result<TakeRecord, TakeError> {
        self.record_from_sidecar_with(id, sidecar, Path::is_file)
    }

    /// Builds a record while delegating file existence to `exists`.
    ///
    /// `list` passes a directory-scan membership test; every other caller
    /// passes [`Path::is_file`] and keeps its per-file checks.
    fn record_from_sidecar_with(
        &self,
        id: &TakeId,
        sidecar: RecordingSidecar,
        exists: impl Fn(&Path) -> bool,
    ) -> Result<TakeRecord, TakeError> {
        if sidecar.wav.trim().is_empty() {
            return Err(TakeError::CorruptSidecar(id.as_str().to_owned()));
        }
        let wav_path = self.resolve_media(&sidecar.wav)?;
        if !exists(&wav_path) {
            return Err(TakeError::MissingWav(wav_path));
        }
        let flac_path = self.optional_media_with(sidecar.flac.as_deref(), &exists)?;
        let vocal_path = self.optional_media_with(sidecar.vocal.as_deref(), &exists)?;
        Ok(TakeRecord {
            id: id.clone(),
            sidecar,
            wav_path,
            flac_path,
            vocal_path,
        })
    }

    fn optional_media_with(
        &self,
        name: Option<&str>,
        exists: &impl Fn(&Path) -> bool,
    ) -> Result<Option<PathBuf>, TakeError> {
        let Some(name) = name else {
            return Ok(None);
        };
        if name.trim().is_empty() {
            return Ok(None);
        }
        let path = self.resolve_media(name)?;
        Ok(exists(&path).then_some(path))
    }

    /// Resolves one sidecar name as a direct child of the root.
    ///
    /// Absolute paths, prefixes, separators, `..` and device names are all
    /// rejected; the returned path is the only projection allowed to be
    /// absolute.
    fn resolve_media(&self, name: &str) -> Result<PathBuf, TakeError> {
        let path = Path::new(name);
        let device_stem = name
            .split('.')
            .next()
            .unwrap_or(name)
            .trim_end_matches([' ', '.'])
            .to_ascii_uppercase();
        let safe = !name.is_empty()
            && !path.is_absolute()
            && path.file_name() == Some(OsStr::new(name))
            && !name.contains(['/', '\\', '\0'])
            && !name.ends_with([' ', '.'])
            && !is_reserved_name(&device_stem);
        if !safe {
            return Err(TakeError::PathOutsideRoot(PathBuf::from(name)));
        }
        Ok(self.root.join(name))
    }
}

struct FinalPaths {
    wav: PathBuf,
    flac: PathBuf,
    vocal: PathBuf,
    json: PathBuf,
}

fn candidate_id(stamp: u64, song_id: &str, attempt: u32) -> TakeId {
    let short = short_song_id(song_id);
    let raw = if attempt == 0 {
        format!("{stamp}-{short}")
    } else {
        format!("{stamp}-{short}-{attempt}")
    };
    // The generated alphabet is `[0-9a-z-]`, so this cannot fail validation.
    TakeId(raw)
}

fn short_song_id(song_id: &str) -> String {
    let short: String = song_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if short.is_empty() {
        "take".to_owned()
    } else {
        short
    }
}

fn normalized_title(title: &str) -> Result<&str, TakeError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(TakeError::InvalidTitle("empty"));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(TakeError::InvalidTitle("too long"));
    }
    Ok(title)
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Restores media moved during a failed commit.
///
/// A failed restore removes the final file instead, so a failed commit never
/// leaves a partially published take behind.
fn restore_moved(moved: Vec<(PathBuf, PathBuf)>) {
    for (final_path, staged_path) in moved {
        if fs::rename(&final_path, &staged_path).is_err() {
            let _ = fs::remove_file(&final_path);
        }
    }
}

/// Pretty JSON to `<path>.tmp`, then rename over `path`.
fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), TakeError> {
    let json = serde_json::to_string_pretty(value)
        .map_err(|error| TakeError::Io(io::Error::other(error)))?;
    let temporary = path.with_extension("json.tmp");
    if let Err(error) = fs::write(&temporary, json).and_then(|()| fs::rename(&temporary, path)) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

fn create_temp_file(parent: &Path) -> Result<(PathBuf, File), TakeError> {
    for attempt in 0..64 {
        let path = parent.join(format!(".kba-export-{}-{attempt}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(TakeError::Io(io::Error::other(
        "no unique temporary export file name",
    )))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod list_scan_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    /// Removes its directory on drop, even when an assertion fails.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kba-take-list-{label}-{}-{nanos}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sidecar(id: &str, created: u64) -> RecordingSidecar {
        RecordingSidecar {
            song_id: "song-1".to_owned(),
            profile: "singer".to_owned(),
            title: "Old Title".to_owned(),
            artist: "Artist".to_owned(),
            start_ms: 10,
            duration_ms: 20,
            sample_rate: 44_100,
            points: 500,
            max_points: 1_000,
            scoring_version: 2,
            key_shift: 1,
            wav: format!("{id}.wav"),
            flac: None,
            vocal: None,
            created_unix_ms: created,
        }
    }

    fn write_sidecar(directory: &Path, id: &str, value: &RecordingSidecar) {
        let text = serde_json::to_string_pretty(value).unwrap();
        fs::write(directory.join(format!("{id}.json")), text).unwrap();
    }

    fn write_media(directory: &Path, name: &str) {
        fs::write(directory.join(name), b"media").unwrap();
    }

    #[test]
    fn list_of_an_empty_directory_is_empty() {
        let root = TempDir::new("empty");
        let store = TakeStore::new(root.path());

        assert!(store.list().is_empty());
    }

    #[test]
    fn list_resolves_media_combinations_and_skips_missing_wavs() {
        let root = TempDir::new("media");
        let store = TakeStore::new(root.path());

        write_media(root.path(), "wav-only.wav");
        write_sidecar(root.path(), "wav-only", &sidecar("wav-only", 1));

        write_media(root.path(), "with-flac.wav");
        write_media(root.path(), "with-flac.flac");
        let mut flac = sidecar("with-flac", 2);
        flac.flac = Some("with-flac.flac".to_owned());
        write_sidecar(root.path(), "with-flac", &flac);

        write_media(root.path(), "with-vocal.wav");
        write_media(root.path(), "with-vocal_vocal.wav");
        let mut vocal = sidecar("with-vocal", 3);
        vocal.vocal = Some("with-vocal_vocal.wav".to_owned());
        write_sidecar(root.path(), "with-vocal", &vocal);

        // A sidecar whose WAV never existed, and one whose WAV was replaced by
        // a directory, are both skipped.
        write_sidecar(root.path(), "ghost", &sidecar("ghost", 4));
        fs::create_dir(root.path().join("blocked.wav")).unwrap();
        write_sidecar(root.path(), "blocked", &sidecar("blocked", 5));

        let listed = store.list();

        assert_eq!(listed.len(), 3);
        let find = |id: &str| {
            listed
                .iter()
                .find(|record| record.id.as_str() == id)
                .unwrap_or_else(|| panic!("{id} should be listed"))
        };

        let wav_only = find("wav-only");
        assert_eq!(wav_only.wav_path, root.path().join("wav-only.wav"));
        assert!(wav_only.flac_path.is_none());
        assert!(wav_only.vocal_path.is_none());

        let with_flac = find("with-flac");
        assert_eq!(
            with_flac.flac_path.as_deref(),
            Some(root.path().join("with-flac.flac").as_path())
        );
        assert!(with_flac.vocal_path.is_none());

        let with_vocal = find("with-vocal");
        assert!(with_vocal.flac_path.is_none());
        assert_eq!(
            with_vocal.vocal_path.as_deref(),
            Some(root.path().join("with-vocal_vocal.wav").as_path())
        );
    }

    #[test]
    fn list_ignores_unknown_files_and_allows_shared_media_names() {
        let root = TempDir::new("unknown");
        let store = TakeStore::new(root.path());
        write_media(root.path(), "shared.wav");
        for (id, created) in [("first", 1), ("second", 2)] {
            let mut entry = sidecar(id, created);
            entry.wav = "shared.wav".to_owned();
            write_sidecar(root.path(), id, &entry);
        }

        // Extra media no sidecar refers to must not create takes or imply
        // optional media for an existing one.
        write_media(root.path(), "orphan.wav");
        write_media(root.path(), "orphan.flac");
        write_media(root.path(), "orphan_vocal.wav");
        write_media(root.path(), "notes.txt");

        let listed = store.list();

        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id.as_str(), "second");
        assert_eq!(listed[1].id.as_str(), "first");
        for record in &listed {
            assert_eq!(record.wav_path, root.path().join("shared.wav"));
            assert!(record.flac_path.is_none());
            assert!(record.vocal_path.is_none());
        }
    }

    #[test]
    fn list_treats_directories_as_absent_media() {
        let root = TempDir::new("media-dirs");
        let store = TakeStore::new(root.path());
        write_media(root.path(), "take.wav");
        fs::create_dir(root.path().join("take.flac")).unwrap();
        fs::create_dir(root.path().join("take_vocal.wav")).unwrap();
        let mut entry = sidecar("take", 1);
        entry.flac = Some("take.flac".to_owned());
        entry.vocal = Some("take_vocal.wav".to_owned());
        write_sidecar(root.path(), "take", &entry);

        let listed = store.list();

        assert_eq!(listed.len(), 1);
        assert!(listed[0].flac_path.is_none());
        assert!(listed[0].vocal_path.is_none());
    }
}
