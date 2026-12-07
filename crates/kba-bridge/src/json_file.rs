//! Mechanics for the JSON files kba keeps beside its library.
//!
//! The playlist, UI-settings and recording stores all need the same pattern:
//! read → serde → `to_string_pretty` → write a temporary file → rename. Each
//! store also has its own user-facing wording for the four write steps and the
//! two read steps. These helpers own the mechanics; callers keep ownership of
//! the wording by matching the typed errors.

use std::fmt;
use std::io;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Failure while reading a JSON file.
#[derive(Debug)]
pub(crate) enum ReadError {
    Io(io::Error),
    Parse(serde_json::Error),
}

/// Failure while writing a JSON file.
#[derive(Debug)]
pub(crate) enum WriteError {
    CreateDir(io::Error),
    Serialize(serde_json::Error),
    Write(io::Error),
    Rename(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Parse(error) => error.fmt(formatter),
        }
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateDir(error) | Self::Write(error) | Self::Rename(error) => {
                error.fmt(formatter)
            }
            Self::Serialize(error) => error.fmt(formatter),
        }
    }
}

/// Reads a JSON file, treating a missing file as `None`.
///
/// Every other I/O or parse failure is returned so the caller can word it.
pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ReadError> {
    match read_required(path) {
        Ok(value) => Ok(Some(value)),
        Err(ReadError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reads a JSON file that is expected to exist.
///
/// Unlike [`read`], a missing file stays an [`ReadError::Io`] failure, which
/// lets call sites keep their existing "could not read" wording.
pub(crate) fn read_required<T: DeserializeOwned>(path: &Path) -> Result<T, ReadError> {
    let data = std::fs::read_to_string(path).map_err(ReadError::Io)?;
    serde_json::from_str(&data).map_err(ReadError::Parse)
}

/// Writes `value` as pretty JSON, replacing the target atomically.
///
/// Parent directories are created first. The new content goes to
/// `<name>.json.tmp` next to the target and is then renamed over it.
pub(crate) fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), WriteError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(WriteError::CreateDir)?;
    }

    let json = serde_json::to_string_pretty(value).map_err(WriteError::Serialize)?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, json).map_err(WriteError::Write)?;
    std::fs::rename(&temporary, path).map_err(WriteError::Rename)
}

/// Rejects ids that cannot safely become a file name.
///
/// The message is shared by every recording operation so callers keep the same
/// user-facing error.
pub(crate) fn safe_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.chars().any(|character| {
            !(character.is_ascii_alphanumeric() || character == '-' || character == '_')
        })
    {
        return Err("非法的作品 id".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
    struct Sample {
        name: String,
        count: u32,
    }

    /// Removes its directory on drop so a failed assertion still cleans up.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "kba-json-file-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn write_then_read_roundtrips() {
        let dir = TempDir::new("roundtrip");
        let path = dir.path().join("nested").join("sample.json");
        let value = Sample {
            name: "作品".to_string(),
            count: 7,
        };

        write(&path, &value).unwrap();
        let loaded: Sample = read(&path).unwrap().expect("file should exist");

        assert_eq!(loaded, value);
        assert!(
            !path.with_extension("json.tmp").exists(),
            "temporary file should be renamed away"
        );
    }

    #[test]
    fn missing_file_is_none() {
        let dir = TempDir::new("missing");
        let path = dir.path().join("absent.json");

        assert!(read::<Sample>(&path).unwrap().is_none());
    }

    #[test]
    fn malformed_json_is_an_error() {
        let dir = TempDir::new("malformed");
        let path = dir.path().join("broken.json");
        std::fs::write(&path, "{ not json").unwrap();

        assert!(matches!(read::<Sample>(&path), Err(ReadError::Parse(_))));
        assert!(matches!(
            read_required::<Sample>(&path),
            Err(ReadError::Parse(_))
        ));
    }

    #[test]
    fn missing_file_is_an_error_for_read_required() {
        let dir = TempDir::new("required");
        let path = dir.path().join("absent.json");

        assert!(matches!(
            read_required::<Sample>(&path),
            Err(ReadError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn safe_id_accepts_portable_names() {
        for id in ["a", "take-01", "take_01", "ABC123", "0"] {
            assert!(safe_id(id).is_ok(), "{id:?} should be accepted");
        }
    }

    #[test]
    fn safe_id_rejects_unsafe_names() {
        for id in ["", "../x", "a b", "a/b", "a\\b", "a.b", "音", "a\0"] {
            assert!(safe_id(id).is_err(), "{id:?} should be rejected");
        }
    }
}
