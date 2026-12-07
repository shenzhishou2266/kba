use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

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
            "kba-take-{label}-{}-{nanos}-{unique}",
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

fn draft(stamp: u64) -> TakeDraft {
    TakeDraft {
        song_id: "abcdefgh-test-song".to_string(),
        profile: "singer".to_string(),
        title: "First Take".to_string(),
        artist: "KBA".to_string(),
        start_ms: 1_000,
        duration_ms: 30_000,
        sample_rate: 48_000,
        points: 4_280,
        max_points: 5_400,
        scoring_version: 2,
        key_shift: -2,
        created_unix_ms: stamp,
    }
}

fn stage(directory: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = directory.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn staged_media(directory: &Path) -> StagedMedia {
    StagedMedia::new(stage(directory, "mix.wav", b"mixed"))
        .with_flac(stage(directory, "mix.flac", b"flac"))
        .with_vocal(stage(directory, "dry_vocal.wav", b"vocal"))
}

fn commit_full(store: &TakeStore, staging: &Path, stamp: u64) -> TakeRecord {
    store.commit(&draft(stamp), &staged_media(staging)).unwrap()
}

fn sidecar(id: &str, created: u64) -> RecordingSidecar {
    RecordingSidecar {
        song_id: "song-1".to_string(),
        profile: "singer".to_string(),
        title: "Old Title".to_string(),
        artist: "Artist".to_string(),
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

fn export_leftovers(directory: &Path) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("kba-export"))
        .collect()
}

#[test]
fn take_id_accepts_portable_names() {
    for value in ["a", "0", "take-01", "take_01", "ABC123", "1700-abcdefgh-12"] {
        assert_eq!(TakeId::new(value).unwrap().as_str(), value);
    }
    let longest = "a".repeat(MAX_ID_CHARS);
    assert!(TakeId::new(&longest).is_ok(), "max length is accepted");
}

#[test]
fn take_id_rejects_reserved_and_unsafe_names() {
    let too_long = "a".repeat(MAX_ID_CHARS + 1);
    for value in [
        "", "../evil", "a/b", "a\\b", "a b", "音", "a.b", "a\0", "CON", "con", "NUL", "AUX",
        "COM1", "lpt9",
    ] {
        assert!(
            matches!(TakeId::new(value), Err(TakeError::InvalidId(_))),
            "{value:?} should be rejected"
        );
    }
    assert!(matches!(
        TakeId::new(&too_long),
        Err(TakeError::InvalidId(_))
    ));
}

#[test]
fn commit_writes_media_and_sidecar() {
    let root = TempDir::new("commit");
    let staging = TempDir::new("commit-staging");
    let store = TakeStore::new(root.path());
    let stamp = 1_700_000_000_000u64;

    let record = commit_full(&store, staging.path(), stamp);

    assert_eq!(record.id.as_str(), format!("{stamp}-abcdefgh"));
    assert_eq!(record.sidecar.created_unix_ms, stamp);
    assert_eq!(record.sidecar.song_id, "abcdefgh-test-song");
    assert_eq!(record.sidecar.profile, "singer");
    assert_eq!(record.sidecar.title, "First Take");
    assert_eq!(record.sidecar.points, 4_280);
    assert_eq!(record.sidecar.max_points, 5_400);
    assert_eq!(record.sidecar.scoring_version, 2);
    assert_eq!(record.sidecar.wav, format!("{}.wav", record.id));
    let flac_name = format!("{}.flac", record.id);
    let vocal_name = format!("{}_vocal.wav", record.id);
    assert_eq!(record.sidecar.flac.as_deref(), Some(flac_name.as_str()));
    assert_eq!(record.sidecar.vocal.as_deref(), Some(vocal_name.as_str()));

    assert!(record.wav_path.is_file(), "mixed WAV should exist");
    assert!(
        record.flac_path.as_ref().is_some_and(|path| path.is_file()),
        "FLAC should exist"
    );
    assert!(
        record
            .vocal_path
            .as_ref()
            .is_some_and(|path| path.is_file()),
        "dry vocal should exist"
    );

    let sidecar_path = root.path().join(format!("{}.json", record.id));
    assert!(sidecar_path.is_file(), "sidecar should be committed last");
    let parsed: RecordingSidecar =
        serde_json::from_str(&fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(parsed, record.sidecar);
}

#[test]
fn commit_requires_a_wav() {
    let root = TempDir::new("commit-wav");
    let staging = TempDir::new("commit-wav-staging");
    let store = TakeStore::new(root.path());

    let error = store
        .commit(
            &draft(1),
            &StagedMedia::new(staging.path().join("absent.wav")),
        )
        .unwrap_err();

    assert!(matches!(error, TakeError::MissingWav(_)));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn commit_allows_missing_optional_media() {
    let root = TempDir::new("commit-optional");
    let staging = TempDir::new("commit-optional-staging");
    let store = TakeStore::new(root.path());
    let wav = stage(staging.path(), "only.wav", b"wav");

    let record = store.commit(&draft(2), &StagedMedia::new(wav)).unwrap();

    assert!(record.flac_path.is_none());
    assert!(record.vocal_path.is_none());
    assert!(record.sidecar.flac.is_none());
    assert!(record.sidecar.vocal.is_none());
    assert!(!root.path().join(format!("{}.flac", record.id)).exists());
    assert!(
        !root
            .path()
            .join(format!("{}_vocal.wav", record.id))
            .exists()
    );
}

#[test]
fn commit_never_overwrites_an_existing_take() {
    let root = TempDir::new("commit-existing");
    let staging = TempDir::new("commit-existing-staging");
    let store = TakeStore::new(root.path());
    let stamp = 42;
    let base = format!("{stamp}-abcdefgh");
    let occupied = root.path().join(format!("{base}.wav"));
    fs::write(&occupied, b"original").unwrap();

    let record = commit_full(&store, staging.path(), stamp);

    assert_eq!(record.id.as_str(), format!("{base}-1"));
    assert_eq!(fs::read(&occupied).unwrap(), b"original");
    assert!(record.wav_path.is_file());
}

#[test]
fn commit_failure_removes_moved_media_and_keeps_staged_files() {
    let root = TempDir::new("commit-failure");
    let staging = TempDir::new("commit-failure-staging");
    let store = TakeStore::new(root.path());
    let stamp = 7;
    let base = format!("{stamp}-abcdefgh");
    // A directory at the temporary sidecar path makes the atomic write fail
    // after the media has already been moved.
    fs::create_dir(root.path().join(format!("{base}.json.tmp"))).unwrap();
    let media = staged_media(staging.path());

    let error = store.commit(&draft(stamp), &media).unwrap_err();

    assert!(matches!(error, TakeError::Io(_)));
    for name in [
        format!("{base}.wav"),
        format!("{base}.flac"),
        format!("{base}_vocal.wav"),
        format!("{base}.json"),
    ] {
        assert!(
            !root.path().join(&name).exists(),
            "{name} should not be published"
        );
    }
    assert!(media.wav.is_file(), "staged WAV should be restored");
    assert!(
        media.flac.as_ref().is_some_and(|path| path.is_file()),
        "staged FLAC should be restored"
    );
    assert!(
        media.vocal.as_ref().is_some_and(|path| path.is_file()),
        "staged vocal should be restored"
    );
}

#[test]
fn list_reads_only_top_level_takes_newest_first() {
    let root = TempDir::new("list");
    let store = TakeStore::new(root.path());
    for (id, created) in [("older", 100), ("newer", 200)] {
        write_media(root.path(), &format!("{id}.wav"));
        write_sidecar(root.path(), id, &sidecar(id, created));
    }
    fs::create_dir_all(root.path().join("nested")).unwrap();
    write_media(&root.path().join("nested"), "inner.wav");
    write_sidecar(&root.path().join("nested"), "inner", &sidecar("inner", 300));
    fs::write(root.path().join("older.json.tmp"), "{}").unwrap();

    let listed = store.list();

    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id.as_str(), "newer");
    assert_eq!(listed[1].id.as_str(), "older");
}

#[test]
fn list_skips_corrupt_and_incomplete_takes() {
    let root = TempDir::new("list-skip");
    let store = TakeStore::new(root.path());
    write_media(root.path(), "good.wav");
    write_sidecar(root.path(), "good", &sidecar("good", 1));

    fs::write(root.path().join("broken.json"), "{ not json").unwrap();

    let mut blank = sidecar("blank-wav", 2);
    blank.wav.clear();
    write_sidecar(root.path(), "blank-wav", &blank);

    let missing = sidecar("missing-wav", 3);
    write_sidecar(root.path(), "missing-wav", &missing);

    let mut escaped = sidecar("escaped", 4);
    escaped.wav = "../escaped.wav".to_string();
    write_sidecar(root.path(), "escaped", &escaped);

    let listed = store.list();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id.as_str(), "good");
}

#[test]
fn get_reports_missing_corrupt_and_incomplete_takes() {
    let root = TempDir::new("get");
    let store = TakeStore::new(root.path());

    assert!(matches!(store.get("absent"), Err(TakeError::NotFound(_))));

    fs::write(root.path().join("broken.json"), "{").unwrap();
    assert!(matches!(
        store.get("broken"),
        Err(TakeError::CorruptSidecar(_))
    ));

    write_sidecar(root.path(), "no-wav", &sidecar("no-wav", 1));
    assert!(matches!(store.get("no-wav"), Err(TakeError::MissingWav(_))));

    assert!(matches!(store.get("../evil"), Err(TakeError::InvalidId(_))));
}

#[test]
fn take_paths_must_stay_inside_the_root() {
    let root = TempDir::new("paths");
    let outside = TempDir::new("paths-outside");
    let store = TakeStore::new(root.path());
    let outside_wav = outside.path().join("absolute.wav");
    fs::write(&outside_wav, b"media").unwrap();

    let mut absolute = sidecar("absolute", 1);
    absolute.wav = outside_wav.to_string_lossy().into_owned();
    write_sidecar(root.path(), "absolute", &absolute);
    assert!(matches!(
        store.get("absolute"),
        Err(TakeError::PathOutsideRoot(_))
    ));

    let mut parent = sidecar("parent", 2);
    parent.wav = "../parent.wav".to_string();
    write_sidecar(root.path(), "parent", &parent);
    assert!(matches!(
        store.get("parent"),
        Err(TakeError::PathOutsideRoot(_))
    ));

    let mut device = sidecar("device", 3);
    device.wav = "CON.wav".to_string();
    write_sidecar(root.path(), "device", &device);
    assert!(matches!(
        store.get("device"),
        Err(TakeError::PathOutsideRoot(_))
    ));

    assert!(store.list().is_empty());
}

#[test]
fn rename_changes_only_the_title_and_keeps_unknown_fields() {
    let root = TempDir::new("rename");
    let staging = TempDir::new("rename-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 100);
    let path = root.path().join(format!("{}.json", record.id));
    let mut value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("future_field".to_string(), json!({"keep": true}));
    fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();

    let renamed = store.rename(record.id.as_str(), "  New Title  ").unwrap();

    assert_eq!(renamed.id, record.id);
    assert_eq!(renamed.sidecar.title, "New Title");
    assert_eq!(renamed.wav_path, record.wav_path);
    assert_eq!(renamed.flac_path, record.flac_path);
    assert_eq!(renamed.vocal_path, record.vocal_path);

    let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["title"], json!("New Title"));
    assert_eq!(after["future_field"], json!({"keep": true}));
    assert_eq!(after["wav"], json!(record.sidecar.wav));
    assert_eq!(after["flac"], json!(record.sidecar.flac));
}

#[test]
fn rename_rejects_blank_and_overlong_titles() {
    let root = TempDir::new("rename-invalid");
    let staging = TempDir::new("rename-invalid-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 101);

    for title in ["", "   "] {
        assert!(matches!(
            store.rename(record.id.as_str(), title),
            Err(TakeError::InvalidTitle("empty"))
        ));
    }
    let too_long = "x".repeat(MAX_TITLE_CHARS + 1);
    assert!(matches!(
        store.rename(record.id.as_str(), &too_long),
        Err(TakeError::InvalidTitle("too long"))
    ));

    assert_eq!(
        store.get(record.id.as_str()).unwrap().sidecar.title,
        "First Take"
    );
}

#[test]
fn rename_failure_keeps_the_original_sidecar() {
    let root = TempDir::new("rename-failure");
    let staging = TempDir::new("rename-failure-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 102);
    let blocker = root.path().join(format!("{}.json.tmp", record.id));
    fs::create_dir(&blocker).unwrap();

    let error = store.rename(record.id.as_str(), "New Title").unwrap_err();

    assert!(matches!(error, TakeError::Io(_)));
    assert_eq!(
        store.get(record.id.as_str()).unwrap().sidecar.title,
        "First Take",
        "the original sidecar must stay intact"
    );

    fs::remove_dir(&blocker).unwrap();
    assert_eq!(
        store
            .rename(record.id.as_str(), "New Title")
            .unwrap()
            .sidecar
            .title,
        "New Title"
    );
}

#[test]
fn delete_removes_media_then_the_sidecar() {
    let root = TempDir::new("delete");
    let staging = TempDir::new("delete-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 200);
    let flac = record.flac_path.clone().unwrap();
    let vocal = record.vocal_path.clone().unwrap();
    let sidecar_path = root.path().join(format!("{}.json", record.id));

    let outcome = store.delete(record.id.as_str()).unwrap();

    assert!(outcome.failed.is_empty());
    assert!(outcome.missing.is_empty());
    assert_eq!(
        outcome.removed,
        vec![
            flac.clone(),
            vocal.clone(),
            record.wav_path.clone(),
            sidecar_path.clone(),
        ]
    );
    for path in [&record.wav_path, &flac, &vocal, &sidecar_path] {
        assert!(!path.exists(), "{} should be gone", path.display());
    }
}

#[test]
fn delete_is_idempotent_for_a_missing_take() {
    let root = TempDir::new("delete-missing");
    let store = TakeStore::new(root.path());
    let expected = root.path().join("absent.json");

    let first = store.delete("absent").unwrap();
    assert!(first.removed.is_empty());
    assert!(first.failed.is_empty());
    assert_eq!(first.missing, vec![expected]);

    let second = store.delete("absent").unwrap();
    assert_eq!(second.missing.len(), 1);
}

#[test]
fn delete_keeps_the_sidecar_when_media_removal_fails() {
    let root = TempDir::new("delete-partial");
    let staging = TempDir::new("delete-partial-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 201);
    let flac = record.flac_path.clone().unwrap();
    let vocal = record.vocal_path.clone().unwrap();
    let sidecar_path = root.path().join(format!("{}.json", record.id));
    // A directory where the WAV is expected makes remove_file fail.
    fs::remove_file(&record.wav_path).unwrap();
    fs::create_dir(&record.wav_path).unwrap();

    let outcome = store.delete(record.id.as_str()).unwrap();

    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].path, record.wav_path);
    assert!(!flac.exists());
    assert!(!vocal.exists());
    assert!(sidecar_path.is_file(), "sidecar is kept for a retry");

    fs::remove_dir(&record.wav_path).unwrap();
    let retry = store.delete(record.id.as_str()).unwrap();
    assert!(retry.failed.is_empty());
    assert!(!sidecar_path.exists());
}

#[test]
fn delete_rejects_media_outside_the_root() {
    let root = TempDir::new("delete-escape");
    let store = TakeStore::new(root.path());
    let mut escaped = sidecar("escaped", 1);
    escaped.wav = "../escaped.wav".to_string();
    write_sidecar(root.path(), "escaped", &escaped);

    assert!(matches!(
        store.delete("escaped"),
        Err(TakeError::PathOutsideRoot(_))
    ));
    assert!(root.path().join("escaped.json").is_file());
}

#[test]
fn export_refuses_an_existing_target_by_default() {
    let root = TempDir::new("export-refuse");
    let staging = TempDir::new("export-refuse-staging");
    let output = TempDir::new("export-refuse-output");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 300);
    let target = output.path().join("copy.wav");
    fs::write(&target, b"old").unwrap();

    let error = store
        .export(record.id.as_str(), &target, false)
        .unwrap_err();

    assert!(matches!(error, TakeError::ExportTargetExists(_)));
    assert_eq!(fs::read(&target).unwrap(), b"old");
}

#[test]
fn export_overwrites_and_leaves_no_temporary_file() {
    let root = TempDir::new("export-overwrite");
    let staging = TempDir::new("export-overwrite-staging");
    let output = TempDir::new("export-overwrite-output");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 301);
    let target = output.path().join("copy.wav");
    fs::write(&target, b"old").unwrap();

    store.export(record.id.as_str(), &target, true).unwrap();

    assert_eq!(
        fs::read(&target).unwrap(),
        fs::read(&record.wav_path).unwrap()
    );
    assert!(
        export_leftovers(output.path()).is_empty(),
        "no temporary export file should remain"
    );
}

#[test]
fn export_rejects_the_source_as_target() {
    let root = TempDir::new("export-same");
    let staging = TempDir::new("export-same-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 302);

    let error = store
        .export(record.id.as_str(), &record.wav_path, true)
        .unwrap_err();

    assert!(matches!(error, TakeError::SourceEqualsTarget));
    assert!(record.wav_path.is_file());
}

#[test]
fn export_failure_cleans_its_temporary_file() {
    let root = TempDir::new("export-failure");
    let staging = TempDir::new("export-failure-staging");
    let output = TempDir::new("export-failure-output");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 303);
    let target = output.path().join("blocked.wav");
    fs::create_dir(&target).unwrap();

    let error = store.export(record.id.as_str(), &target, true).unwrap_err();

    assert!(matches!(error, TakeError::Io(_)));
    assert!(target.is_dir());
    assert!(
        export_leftovers(output.path()).is_empty(),
        "a failed rename must remove its temporary file"
    );
}

#[test]
fn remix_source_returns_the_existing_vocal_stem() {
    let root = TempDir::new("remix");
    let staging = TempDir::new("remix-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 400);

    let (resolved, vocal) = store.remix_source(record.id.as_str()).unwrap();

    assert_eq!(resolved.id, record.id);
    assert_eq!(Some(&vocal), record.vocal_path.as_ref());
    assert!(vocal.is_file());
}

#[test]
fn remix_source_errors_without_a_vocal_stem() {
    let root = TempDir::new("remix-missing");
    let staging = TempDir::new("remix-missing-staging");
    let store = TakeStore::new(root.path());
    let record = commit_full(&store, staging.path(), 401);
    let no_vocal = store
        .commit(
            &draft(402),
            &StagedMedia::new(stage(staging.path(), "dry.wav", b"wav")),
        )
        .unwrap();

    assert!(matches!(
        store.remix_source(no_vocal.id.as_str()),
        Err(TakeError::MissingVocalStem(_))
    ));

    fs::remove_file(record.vocal_path.as_ref().unwrap()).unwrap();
    assert!(matches!(
        store.remix_source(record.id.as_str()),
        Err(TakeError::MissingVocalStem(_))
    ));
}

#[test]
fn legacy_sidecar_with_missing_fields_still_reads() {
    let root = TempDir::new("legacy");
    let store = TakeStore::new(root.path());
    let id = "100-abcdefgh";
    write_media(root.path(), &format!("{id}.wav"));
    let legacy = json!({
        "song_id": "song-1",
        "title": "Old",
        "artist": "Artist",
        "wav": format!("{id}.wav")
    });
    let sidecar_path = root.path().join(format!("{id}.json"));
    fs::write(
        &sidecar_path,
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();

    let record = store.get(id).unwrap();

    assert_eq!(record.id.as_str(), id);
    assert_eq!(record.sidecar.profile, "");
    assert_eq!(record.sidecar.points, 0);
    assert_eq!(record.sidecar.max_points, 0);
    assert_eq!(record.sidecar.scoring_version, 0);
    assert_eq!(record.sidecar.key_shift, 0);
    assert_eq!(record.sidecar.created_unix_ms, 0);
    assert!(record.sidecar.flac.is_none());
    assert!(record.sidecar.vocal.is_none());
    assert!(record.flac_path.is_none());
    assert!(record.vocal_path.is_none());

    assert_eq!(store.list().len(), 1);

    let renamed = store.rename(id, "New").unwrap();
    assert_eq!(renamed.sidecar.title, "New");
    let after: Value = serde_json::from_str(&fs::read_to_string(&sidecar_path).unwrap()).unwrap();
    assert_eq!(after["song_id"], json!("song-1"));
    assert_eq!(after["wav"], json!(format!("{id}.wav")));
    assert_eq!(after["title"], json!("New"));
}
