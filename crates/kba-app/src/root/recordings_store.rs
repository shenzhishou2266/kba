//! Shared saved-take and profile data.
//!
//! One store owns both datasets so the Works list, the leaderboard and the
//! sing menu never keep their own copies. Filtering and ranking are delegated
//! to `kba_core::leaderboard`, which keeps every screen's answers identical.

use std::collections::HashMap;

use kba_core::leaderboard::{
    LeaderboardRange, LeaderboardSongRow, best_take_for_song, recordings_for_song,
    top_takes_by_song,
};
use kba_core::{ProfileView, RecordingView, SongView};

/// Profile used when the backend has not chosen one yet.
pub(crate) const DEFAULT_PROFILE: &str = "我";

/// The single owner of saved takes and the profile list.
#[derive(Default)]
pub(crate) struct RecordingsStore {
    recordings: Vec<RecordingView>,
    profiles: ProfileView,
    /// Best take per profile for every song, rebuilt once whenever the take
    /// list changes. Render paths borrow these rows instead of cloning the
    /// song's takes and re-ranking them every frame.
    top_by_song: HashMap<String, Vec<LeaderboardSongRow>>,
}

impl RecordingsStore {
    pub(crate) fn apply_recordings(&mut self, recordings: Vec<RecordingView>) {
        self.recordings = recordings;
        self.rebuild_top_index();
    }

    fn rebuild_top_index(&mut self) {
        self.top_by_song = top_takes_by_song(&self.recordings);
    }

    pub(crate) fn apply_profiles(&mut self, profiles: ProfileView) {
        self.profiles = profiles;
    }

    pub(crate) fn all(&self) -> &[RecordingView] {
        &self.recordings
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.recordings.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.recordings.len()
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.recordings.iter().any(|item| item.id == id)
    }

    pub(crate) fn find(&self, id: &str) -> Option<&RecordingView> {
        self.recordings.iter().find(|item| item.id == id)
    }

    /// Saved takes of one song, in the order the backend returned them.
    #[cfg(test)]
    pub(crate) fn for_song<'a>(
        &'a self,
        song_id: &'a str,
    ) -> impl Iterator<Item = &'a RecordingView> + 'a {
        self.recordings
            .iter()
            .filter(move |item| item.song_id == song_id)
    }

    /// Active singer, falling back to [`DEFAULT_PROFILE`] when none is set.
    pub(crate) fn active_profile(&self) -> &str {
        self.profiles.active.as_deref().unwrap_or(DEFAULT_PROFILE)
    }

    /// Active singer as stored, for labels that have their own empty text.
    pub(crate) fn active_profile_name(&self) -> Option<&str> {
        self.profiles.active.as_deref()
    }

    pub(crate) fn names(&self) -> &[String] {
        &self.profiles.names
    }

    /// Best scored take the active singer has on `song_id`, as `(points, max)`.
    pub(crate) fn best_for(&self, song_id: &str) -> Option<(u32, u32)> {
        best_take_for_song(&self.recordings, song_id, self.active_profile())
    }

    /// Best take per singer on `song_id`, highest first. The rows are the
    /// store's cached index; `limit` only narrows the borrowed slice.
    pub(crate) fn top_for(&self, song_id: &str, limit: usize) -> &[LeaderboardSongRow] {
        match self.top_by_song.get(song_id) {
            Some(rows) => &rows[..rows.len().min(limit)],
            None => &[],
        }
    }

    /// Saved takes of one song narrowed by the leaderboard filters. The core
    /// query owns profile/range/search matching; this only supplies the data.
    pub(crate) fn recordings_for_song(
        &self,
        songs: &[SongView],
        song_id: &str,
        profile: Option<&str>,
        range: LeaderboardRange,
        query: &str,
        now_unix_secs: u64,
    ) -> Vec<RecordingView> {
        recordings_for_song(
            &self.recordings,
            songs,
            song_id,
            profile,
            range,
            query,
            now_unix_secs,
        )
    }

    /// Drops a take after the backend confirmed its deletion.
    pub(crate) fn retain_after_delete(&mut self, id: &str) {
        let before = self.recordings.len();
        self.recordings.retain(|item| item.id != id);
        if self.recordings.len() != before {
            self.rebuild_top_index();
        }
    }

    /// Applies the new title after the backend confirmed a rename. The top
    /// index carries no title, so it stays valid.
    pub(crate) fn rename(&mut self, id: &str, title: String) {
        if let Some(item) = self.recordings.iter_mut().find(|item| item.id == id) {
            item.title = title;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(profile: &str, song_id: &str, points: u32, played_at_secs: u64) -> RecordingView {
        RecordingView {
            id: format!("{song_id}-{profile}-{played_at_secs}-{points}"),
            song_id: song_id.to_string(),
            profile: profile.to_string(),
            title: format!("{song_id} take"),
            artist: String::new(),
            start_ms: 0,
            duration_ms: 0,
            created_unix_ms: played_at_secs * 1000,
            points,
            max_points: 1_000,
            scoring_version: 2,
            key_shift: 0,
            wav_path: String::new(),
            flac_path: None,
            vocal_path: None,
        }
    }

    fn store() -> RecordingsStore {
        let mut store = RecordingsStore::default();
        store.apply_recordings(vec![
            recording("alice", "s1", 800, 100),
            recording("bob", "s1", 900, 200),
            recording("alice", "s1", 950, 300),
            recording("alice", "s2", 700, 400),
        ]);
        store
    }

    #[test]
    fn apply_recordings_replaces_the_dataset() {
        let mut store = RecordingsStore::default();
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);

        store.apply_recordings(vec![recording("alice", "s1", 800, 100)]);
        assert_eq!(store.len(), 1);
        assert_eq!(store.all()[0].points, 800);

        store.apply_recordings(Vec::new());
        assert!(store.is_empty());
    }

    #[test]
    fn for_song_filters_by_song_id() {
        let store = store();
        let s1: Vec<&RecordingView> = store.for_song("s1").collect();
        assert_eq!(s1.len(), 3);
        assert!(s1.iter().all(|item| item.song_id == "s1"));

        let s2: Vec<&RecordingView> = store.for_song("s2").collect();
        assert_eq!(s2.len(), 1);

        assert_eq!(store.for_song("missing").count(), 0);
    }

    #[test]
    fn active_profile_falls_back_to_default() {
        let mut store = RecordingsStore::default();
        assert_eq!(store.active_profile(), DEFAULT_PROFILE);
        assert_eq!(store.active_profile_name(), None);

        store.apply_profiles(ProfileView {
            active: Some("alice".to_string()),
            names: vec!["alice".to_string(), "bob".to_string()],
        });
        assert_eq!(store.active_profile(), "alice");
        assert_eq!(store.active_profile_name(), Some("alice"));
        assert_eq!(store.names().len(), 2);

        store.apply_profiles(ProfileView {
            active: None,
            names: vec!["bob".to_string()],
        });
        assert_eq!(store.active_profile(), DEFAULT_PROFILE);
    }

    #[test]
    fn best_for_delegates_to_the_core_query() {
        let mut store = store();
        store.apply_profiles(ProfileView {
            active: Some("alice".to_string()),
            names: vec!["alice".to_string(), "bob".to_string()],
        });

        assert_eq!(store.best_for("s1"), Some((950, 1_000)));
        assert_eq!(store.best_for("s2"), Some((700, 1_000)));
        assert_eq!(store.best_for("missing"), None);

        store.apply_profiles(ProfileView {
            active: Some("bob".to_string()),
            ..ProfileView::default()
        });
        assert_eq!(store.best_for("s1"), Some((900, 1_000)));
        assert_eq!(store.best_for("s2"), None);
    }

    #[test]
    fn top_for_delegates_to_the_core_query() {
        let store = store();
        let rows = store.top_for("s1", 5);
        let summary: Vec<(&str, u32)> = rows
            .iter()
            .map(|row| (row.profile.as_str(), row.points))
            .collect();
        assert_eq!(summary, vec![("alice", 950), ("bob", 900)]);
        assert_eq!(
            rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
            vec![1, 2]
        );

        assert_eq!(store.top_for("s1", 1).len(), 1);
        assert!(store.top_for("missing", 5).is_empty());
    }

    #[test]
    fn top_for_serves_the_rebuilt_index() {
        let store = store();
        let expected = kba_core::leaderboard::top_takes_for_song(store.all(), "s1", usize::MAX);

        assert_eq!(store.top_for("s1", usize::MAX), expected.as_slice());
        assert_eq!(store.top_for("s1", 99).len(), expected.len());
        assert!(store.top_for("s1", 0).is_empty());
    }

    #[test]
    fn top_index_refreshes_after_delete_and_apply() {
        let mut store = store();

        store.retain_after_delete("s1-alice-300-950");
        let summary: Vec<(&str, u32)> = store
            .top_for("s1", 5)
            .iter()
            .map(|row| (row.profile.as_str(), row.points))
            .collect();
        assert_eq!(summary, vec![("bob", 900), ("alice", 800)]);

        store.apply_recordings(vec![recording("carol", "s1", 1_000, 400)]);
        let summary: Vec<(&str, u32)> = store
            .top_for("s1", 5)
            .iter()
            .map(|row| (row.profile.as_str(), row.points))
            .collect();
        assert_eq!(summary, vec![("carol", 1_000)]);
        assert!(store.top_for("s2", 5).is_empty());
    }

    #[test]
    fn recordings_for_song_respects_profile_and_range() {
        let store = store();
        let all = store.recordings_for_song(&[], "s1", None, LeaderboardRange::All, "", u64::MAX);
        assert_eq!(all.len(), 3);
        // Newest first, as the core query returns them.
        assert_eq!(
            all.iter()
                .map(|item| item.created_unix_ms / 1000)
                .collect::<Vec<_>>(),
            vec![300, 200, 100]
        );

        let alice = store.recordings_for_song(
            &[],
            "s1",
            Some("alice"),
            LeaderboardRange::All,
            "",
            u64::MAX,
        );
        assert_eq!(alice.len(), 2);
        assert!(alice.iter().all(|item| item.profile == "alice"));

        assert!(
            store
                .recordings_for_song(&[], "s1", None, LeaderboardRange::Days7, "", 10_000_000)
                .is_empty()
        );
    }

    #[test]
    fn retain_after_delete_drops_only_the_matching_take() {
        let mut store = store();
        let id = store.all()[0].id.clone();

        store.retain_after_delete(&id);
        assert_eq!(store.len(), 3);
        assert!(!store.contains(&id));
        assert!(store.find(&id).is_none());
        assert_eq!(store.for_song("s1").count(), 2);

        store.retain_after_delete("missing");
        assert_eq!(store.len(), 3);
    }

    #[test]
    fn rename_updates_only_the_matching_take() {
        let mut store = store();
        let id = store.all()[1].id.clone();

        store.rename(&id, "new title".to_string());
        assert_eq!(
            store.find(&id).map(|item| item.title.as_str()),
            Some("new title")
        );
        assert_eq!(store.all()[0].title, "s1 take");

        store.rename("missing", "ignored".to_string());
        assert_eq!(store.len(), 4);
    }

    #[test]
    fn empty_store_queries_return_nothing() {
        let store = RecordingsStore::default();
        assert!(store.is_empty());
        assert_eq!(store.best_for("s1"), None);
        assert!(store.top_for("s1", 5).is_empty());
        assert_eq!(store.for_song("s1").count(), 0);
        assert!(store.find("any").is_none());
        assert_eq!(store.active_profile(), DEFAULT_PROFILE);
        assert!(store.names().is_empty());
    }
}
