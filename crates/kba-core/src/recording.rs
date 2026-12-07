//! The JSON sidecar written next to every saved take.
//!
//! The audio engine serializes this type and the bridge deserializes it, so the
//! on-disk field names must stay stable. Every field tolerates absence: older
//! sidecars predate `points`, `max_points`, `scoring_version`, `key_shift`,
//! `created_unix_ms` and the profile split, and a missing value simply takes
//! its default. Old takes with no points/max are shown as "unscored" rather
//! than being migrated.

use serde::{Deserialize, Serialize};

/// Metadata stored as `<take>.json` beside a recording's WAV/FLAC/vocal files.
///
/// Paths are file names relative to the recordings directory, not absolute
/// paths. `profile` may be empty in older sidecars; the reader maps that to the
/// default singer ("我").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSidecar {
    #[serde(default)]
    pub song_id: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub sample_rate: u32,
    /// Total points earned by the take.
    #[serde(default)]
    pub points: u32,
    /// Maximum points available for the take (100 × valid lines).
    #[serde(default)]
    pub max_points: u32,
    /// Formula version used for `points` / `max_points`; 0 = unscored.
    #[serde(default)]
    pub scoring_version: u32,
    /// Semitones used while singing; the saved mix already honours this.
    #[serde(default)]
    pub key_shift: i32,
    #[serde(default)]
    pub wav: String,
    #[serde(default)]
    pub flac: Option<String>,
    #[serde(default)]
    pub vocal: Option<String>,
    /// Milliseconds since the Unix epoch.
    #[serde(default)]
    pub created_unix_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::RecordingSidecar;

    fn sidecar() -> RecordingSidecar {
        RecordingSidecar {
            song_id: "abcdefgh-test-song".to_string(),
            profile: "tester".to_string(),
            title: "Test Take".to_string(),
            artist: "KBA".to_string(),
            start_ms: 1_200,
            duration_ms: 30_000,
            sample_rate: 48_000,
            points: 4_280,
            max_points: 5_400,
            scoring_version: 2,
            key_shift: -2,
            wav: "take.wav".to_string(),
            flac: Some("take.flac".to_string()),
            vocal: None,
            created_unix_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn sidecar_roundtrips_through_json() {
        let original = sidecar();
        let json = serde_json::to_string(&original).expect("sidecar should serialize");
        let parsed: RecordingSidecar = serde_json::from_str(&json).expect("sidecar should parse");

        assert_eq!(parsed, original);
        assert_eq!(parsed.created_unix_ms, 1_700_000_000_000);
        assert_eq!(parsed.flac.as_deref(), Some("take.flac"));
        assert!(parsed.vocal.is_none());

        // The JSON names are the stable on-disk contract.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        for key in [
            "song_id",
            "profile",
            "title",
            "artist",
            "start_ms",
            "duration_ms",
            "sample_rate",
            "points",
            "max_points",
            "scoring_version",
            "key_shift",
            "wav",
            "flac",
            "vocal",
            "created_unix_ms",
        ] {
            assert!(
                value.get(key).is_some(),
                "serialized sidecar should contain {key:?}"
            );
        }
        assert!(
            value["created_unix_ms"].is_u64(),
            "created_unix_ms should be an integer"
        );
    }

    #[test]
    fn minimal_json_fills_default_fields() {
        let json = r#"{
            "song_id": "song-1",
            "title": "Title",
            "artist": "Artist",
            "start_ms": 100,
            "duration_ms": 2000,
            "sample_rate": 44100,
            "wav": "take.wav"
        }"#;
        let parsed: RecordingSidecar = serde_json::from_str(json).expect("minimal sidecar parses");

        assert_eq!(parsed.song_id, "song-1");
        assert_eq!(parsed.title, "Title");
        assert_eq!(parsed.artist, "Artist");
        assert_eq!(parsed.start_ms, 100);
        assert_eq!(parsed.duration_ms, 2_000);
        assert_eq!(parsed.sample_rate, 44_100);
        assert_eq!(parsed.wav, "take.wav");

        assert_eq!(parsed.profile, "");
        assert_eq!(parsed.points, 0);
        assert_eq!(parsed.max_points, 0);
        assert_eq!(parsed.scoring_version, 0);
        assert_eq!(parsed.key_shift, 0);
        assert_eq!(parsed.created_unix_ms, 0);
        assert!(parsed.flac.is_none());
        assert!(parsed.vocal.is_none());
    }
}
