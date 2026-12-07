//! Leaderboard panel state: tabs, filters, search and the derived rows.
//!
//! The panel owns only the view state. Saved takes and the song catalog stay
//! in `RecordingsStore` and `Catalog`; every caller passes the slices it needs
//! to `rebuild`, so the panel never reaches back into `RootView`.

use std::sync::Arc;

use gpui::{Entity, ScrollHandle, UniformListScrollHandle, point, px};
use kba_core::leaderboard::{
    LeaderboardFilter, LeaderboardHistoryRow, LeaderboardOverallRow, LeaderboardRange,
    LeaderboardSongRow, recordings_for_song,
};
use kba_core::{RecordingView, SongView};

use crate::text_input::TextInput;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LeaderboardTab {
    #[default]
    Overall,
    Song,
    History,
}

/// Filtered take list behind the "related recordings" overlay. Built when the
/// overlay opens (and refreshed on data/filter changes), so each frame borrows
/// the same list instead of re-running the query.
struct LeaderboardRecordingsCache {
    song_id: String,
    profile: Option<String>,
    rows: Vec<Arc<RecordingView>>,
}

/// State owned by the leaderboard screen. The recordings detail overlay stays
/// on `RootView` until the overlay host takes over every modal.
pub(crate) struct LeaderboardPanel {
    pub(crate) leaderboard_tab: LeaderboardTab,
    pub(crate) leaderboard_profile: Option<String>,
    pub(crate) leaderboard_range: LeaderboardRange,
    pub(crate) leaderboard_search_input: Option<Entity<TextInput>>,
    pub(crate) leaderboard_search: String,
    pub(crate) leaderboard_song: Option<String>,
    pub(crate) leaderboard_overall: Vec<LeaderboardOverallRow>,
    pub(crate) leaderboard_song_rows: Vec<LeaderboardSongRow>,
    pub(crate) leaderboard_history: Vec<LeaderboardHistoryRow>,
    recordings_overlay: Option<LeaderboardRecordingsCache>,
    pub(crate) leaderboard_scroll: UniformListScrollHandle,
}

impl Default for LeaderboardPanel {
    fn default() -> Self {
        Self {
            leaderboard_tab: LeaderboardTab::default(),
            leaderboard_profile: None,
            leaderboard_range: LeaderboardRange::default(),
            leaderboard_search_input: None,
            leaderboard_search: String::new(),
            leaderboard_song: None,
            leaderboard_overall: Vec::new(),
            leaderboard_song_rows: Vec::new(),
            leaderboard_history: Vec::new(),
            recordings_overlay: None,
            leaderboard_scroll: UniformListScrollHandle::new(),
        }
    }
}

impl LeaderboardPanel {
    pub(crate) fn new(search_input: Entity<TextInput>) -> Self {
        Self {
            leaderboard_search_input: Some(search_input),
            ..Self::default()
        }
    }

    /// Switches the visible tab. The rows do not depend on it, so no rebuild.
    /// Returns `false` when the tab was already selected.
    pub(crate) fn set_tab(&mut self, tab: LeaderboardTab) -> bool {
        if self.leaderboard_tab == tab {
            return false;
        }
        self.leaderboard_tab = tab;
        self.reset_scroll();
        true
    }

    /// Changes the profile filter and rebuilds against the supplied data.
    /// Returns `false` when the profile was already selected.
    pub(crate) fn set_profile(
        &mut self,
        profile: Option<String>,
        recordings: &[RecordingView],
        songs: &[SongView],
        now_unix_secs: u64,
    ) -> bool {
        if self.leaderboard_profile == profile {
            return false;
        }
        self.leaderboard_profile = profile;
        self.rebuild(recordings, songs, now_unix_secs);
        self.reset_scroll();
        true
    }

    /// Changes the time range and rebuilds against the supplied data.
    /// Returns `false` when the range was already selected.
    pub(crate) fn set_range(
        &mut self,
        range: LeaderboardRange,
        recordings: &[RecordingView],
        songs: &[SongView],
        now_unix_secs: u64,
    ) -> bool {
        if self.leaderboard_range == range {
            return false;
        }
        self.leaderboard_range = range;
        self.rebuild(recordings, songs, now_unix_secs);
        self.reset_scroll();
        true
    }

    /// Stores the search text with the same trimming the poll used before.
    /// Returns `false` when the trimmed text did not change.
    pub(crate) fn set_search(&mut self, query: String) -> bool {
        let query = query.trim().to_string();
        if query == self.leaderboard_search {
            return false;
        }
        self.leaderboard_search = query;
        true
    }

    /// Clears the search text and rebuilds. Clearing the input entity stays
    /// with `RootView`, because that needs a GPUI context.
    pub(crate) fn clear_search(
        &mut self,
        recordings: &[RecordingView],
        songs: &[SongView],
        now_unix_secs: u64,
    ) {
        self.leaderboard_search.clear();
        self.rebuild(recordings, songs, now_unix_secs);
        self.reset_scroll();
    }

    /// Selects the song shown on the per-song tab. Navigation stays with
    /// `RootView`.
    pub(crate) fn open_song(&mut self, song_id: String) {
        self.leaderboard_song = Some(song_id);
        self.leaderboard_tab = LeaderboardTab::Song;
    }

    /// Replaces the cached take list behind the recordings overlay. Returns
    /// how many takes matched so the caller can skip an empty overlay.
    pub(crate) fn show_recordings(
        &mut self,
        song_id: String,
        profile: Option<String>,
        rows: Vec<RecordingView>,
    ) -> usize {
        let count = rows.len();
        self.recordings_overlay = Some(LeaderboardRecordingsCache {
            song_id,
            profile,
            rows: rows.into_iter().map(Arc::new).collect(),
        });
        count
    }

    /// Cached takes behind the recordings overlay, built by
    /// [`Self::show_recordings`] and refreshed by [`Self::rebuild`].
    pub(crate) fn recordings_overlay(&self) -> &[Arc<RecordingView>] {
        self.recordings_overlay
            .as_ref()
            .map(|cache| cache.rows.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn reset_scroll(&self) {
        self.leaderboard_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    pub(crate) fn scroll_handle(&self) -> ScrollHandle {
        self.leaderboard_scroll.0.borrow().base_handle.clone()
    }

    /// Clears the profile filter when its singer no longer exists in the
    /// profile store. A singer that still exists but has no takes stays
    /// selected and shows an empty board, as before.
    ///
    /// Returns `true` when the filter was dropped.
    pub(crate) fn reconcile_profile(&mut self, valid_names: &[String]) -> bool {
        if self
            .leaderboard_profile
            .as_deref()
            .is_some_and(|profile| !valid_names.iter().any(|name| name == profile))
        {
            self.leaderboard_profile = None;
            return true;
        }
        false
    }

    /// Rebuilds the three row lists from the current filters.
    ///
    /// Profile validity is checked by [`Self::reconcile_profile`] before this
    /// runs; the core query keeps owning profile/range/search matching.
    pub(crate) fn rebuild(
        &mut self,
        recordings: &[RecordingView],
        songs: &[SongView],
        now_unix_secs: u64,
    ) {
        let query = self.leaderboard_search.trim().to_lowercase();
        let filter = LeaderboardFilter {
            profile: self.leaderboard_profile.clone(),
            range: self.leaderboard_range,
            query: query.clone(),
            selected_song: self.leaderboard_song.clone(),
            now_unix_secs,
        };
        let view = kba_core::leaderboard::build(recordings, songs, &filter);

        self.leaderboard_overall = view.overall;
        self.leaderboard_song_rows = view.song;
        self.leaderboard_history = view.history;

        // Keep the overlay's cached rows consistent with the filters and the
        // data that just replaced the store's take list.
        if let Some(cache) = self.recordings_overlay.as_mut() {
            let rows = recordings_for_song(
                recordings,
                songs,
                &cache.song_id,
                cache.profile.as_deref(),
                self.leaderboard_range,
                &query,
                now_unix_secs,
            );
            cache.rows = rows.into_iter().map(Arc::new).collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_SECS: u64 = 86_400;
    const NOW: u64 = 1_000_000;

    fn song(id: &str, title: &str, artist: &str) -> SongView {
        SongView {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            ..SongView::default()
        }
    }

    fn recording(
        id: &str,
        profile: &str,
        song_id: &str,
        points: u32,
        played_at: u64,
    ) -> RecordingView {
        RecordingView {
            id: id.to_string(),
            song_id: song_id.to_string(),
            profile: profile.to_string(),
            title: format!("{song_id} take"),
            created_unix_ms: played_at * 1000,
            points,
            max_points: 1_000,
            scoring_version: 2,
            ..RecordingView::default()
        }
    }

    fn songs() -> Vec<SongView> {
        vec![song("s1", "Alpha", "Alice"), song("s2", "Bravo", "Bob")]
    }

    fn recordings() -> Vec<RecordingView> {
        vec![
            recording("r-old", "alice", "s1", 700, NOW - 10 * DAY_SECS),
            recording("r-new", "alice", "s1", 900, NOW - DAY_SECS),
            recording("r-bob", "bob", "s1", 950, NOW - 3_600),
            recording("r-carol", "carol", "s2", 800, NOW - 7_200),
        ]
    }

    fn names() -> Vec<String> {
        vec![
            "alice".to_string(),
            "bob".to_string(),
            "carol".to_string(),
            "dave".to_string(),
        ]
    }

    fn panel() -> LeaderboardPanel {
        LeaderboardPanel::default()
    }

    fn overlay_rows(
        recordings: &[RecordingView],
        songs: &[SongView],
        song_id: &str,
        profile: Option<&str>,
        now: u64,
    ) -> Vec<RecordingView> {
        recordings_for_song(
            recordings,
            songs,
            song_id,
            profile,
            LeaderboardRange::All,
            "",
            now,
        )
    }

    #[test]
    fn defaults_are_overall_all_and_no_profile() {
        let panel = panel();
        assert_eq!(panel.leaderboard_tab, LeaderboardTab::Overall);
        assert_eq!(panel.leaderboard_range, LeaderboardRange::All);
        assert_eq!(panel.leaderboard_profile, None);
        assert!(panel.leaderboard_search.is_empty());
        assert!(panel.leaderboard_search_input.is_none());
        assert!(panel.leaderboard_song.is_none());
        assert!(panel.leaderboard_overall.is_empty());
        assert!(panel.leaderboard_song_rows.is_empty());
        assert!(panel.leaderboard_history.is_empty());
        assert!(panel.recordings_overlay().is_empty());
    }

    #[test]
    fn set_tab_switches_without_rebuilding() {
        let mut panel = panel();
        panel.rebuild(&recordings(), &songs(), NOW);
        let overall = panel.leaderboard_overall.clone();

        assert!(panel.set_tab(LeaderboardTab::Song));
        assert_eq!(panel.leaderboard_tab, LeaderboardTab::Song);
        assert_eq!(panel.leaderboard_overall, overall);
        assert!(!panel.set_tab(LeaderboardTab::Song));
    }

    #[test]
    fn set_profile_and_set_range_rebuild_immediately() {
        let mut panel = panel();
        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_history.len(), 4);

        assert!(panel.set_profile(Some("alice".to_string()), &recordings(), &songs(), NOW));
        assert_eq!(panel.leaderboard_profile.as_deref(), Some("alice"));
        assert_eq!(panel.leaderboard_history.len(), 2);
        assert!(
            panel
                .leaderboard_history
                .iter()
                .all(|row| row.profile == "alice")
        );
        assert!(!panel.set_profile(Some("alice".to_string()), &recordings(), &songs(), NOW));

        // Seven-day range drops the ten-day-old alice take.
        assert!(panel.set_range(LeaderboardRange::Days7, &recordings(), &songs(), NOW));
        assert_eq!(panel.leaderboard_range, LeaderboardRange::Days7);
        assert_eq!(panel.leaderboard_history.len(), 1);

        assert!(panel.set_profile(None, &recordings(), &songs(), NOW));
        assert_eq!(panel.leaderboard_history.len(), 3);
        assert!(!panel.set_range(LeaderboardRange::Days7, &recordings(), &songs(), NOW));
    }

    #[test]
    fn empty_input_builds_empty_rows() {
        let mut panel = panel();
        panel.rebuild(&[], &[], NOW);
        assert!(panel.leaderboard_overall.is_empty());
        assert!(panel.leaderboard_song_rows.is_empty());
        assert!(panel.leaderboard_history.is_empty());
    }

    #[test]
    fn existing_profile_without_recordings_keeps_the_filter() {
        let mut panel = panel();
        // dave exists in the profile store but has no takes.
        assert!(panel.set_profile(Some("dave".to_string()), &recordings(), &songs(), NOW));
        assert_eq!(panel.leaderboard_profile.as_deref(), Some("dave"));
        assert!(panel.leaderboard_history.is_empty());

        assert!(!panel.reconcile_profile(&names()));
        assert_eq!(panel.leaderboard_profile.as_deref(), Some("dave"));

        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_profile.as_deref(), Some("dave"));
        assert!(panel.leaderboard_overall.is_empty());
        assert!(panel.leaderboard_history.is_empty());
    }

    #[test]
    fn profile_missing_from_the_store_falls_back_to_all_singers() {
        let mut panel = panel();
        assert!(panel.set_profile(Some("ghost".to_string()), &recordings(), &songs(), NOW));
        assert_eq!(panel.leaderboard_profile.as_deref(), Some("ghost"));

        assert!(panel.reconcile_profile(&names()));
        assert_eq!(panel.leaderboard_profile, None);

        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_history.len(), 4);
    }

    #[test]
    fn search_trims_and_matches_case_insensitively() {
        let mut panel = panel();
        assert!(panel.set_search("  ALPHA  ".to_string()));
        assert_eq!(panel.leaderboard_search, "ALPHA");
        assert!(!panel.set_search("ALPHA".to_string()));
        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_overall.len(), 1);
        assert_eq!(panel.leaderboard_overall[0].song_id, "s1");

        assert!(panel.set_search("   ".to_string()));
        assert!(panel.leaderboard_search.is_empty());
        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_overall.len(), 2);
    }

    #[test]
    fn clear_search_clears_the_text_and_rebuilds() {
        let mut panel = panel();
        panel.set_search("bravo".to_string());
        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_overall.len(), 1);

        panel.clear_search(&recordings(), &songs(), NOW);
        assert!(panel.leaderboard_search.is_empty());
        assert_eq!(panel.leaderboard_overall.len(), 2);
    }

    #[test]
    fn open_song_selects_the_song_tab() {
        let mut panel = panel();
        panel.open_song("s1".to_string());
        assert_eq!(panel.leaderboard_tab, LeaderboardTab::Song);
        assert_eq!(panel.leaderboard_song.as_deref(), Some("s1"));

        panel.rebuild(&recordings(), &songs(), NOW);
        assert_eq!(panel.leaderboard_song_rows.len(), 2);
        assert_eq!(panel.leaderboard_song_rows[0].profile, "bob");
        assert_eq!(panel.leaderboard_song_rows[0].points, 950);
        assert_eq!(panel.leaderboard_song_rows[1].profile, "alice");
        assert_eq!(panel.leaderboard_song_rows[1].points, 900);
    }

    #[test]
    fn reset_scroll_is_safe_without_a_list() {
        let panel = panel();
        panel.reset_scroll();
        panel.reset_scroll();
        let _ = panel.scroll_handle();
    }

    #[test]
    fn recordings_overlay_is_cached_and_refreshed_by_rebuild() {
        let songs = songs();
        let mut recordings = recordings();
        let mut panel = panel();

        let rows = overlay_rows(&recordings, &songs, "s1", Some("alice"), NOW);
        assert_eq!(
            panel.show_recordings("s1".to_string(), Some("alice".to_string()), rows),
            2
        );
        assert_eq!(panel.recordings_overlay().len(), 2);
        assert_eq!(panel.recordings_overlay()[0].id, "r-new");

        // A later data refresh keeps the filter and rebuilds the cached list.
        recordings.retain(|recording| recording.id != "r-new");
        panel.rebuild(&recordings, &songs, NOW);
        assert_eq!(panel.recordings_overlay().len(), 1);
        assert_eq!(panel.recordings_overlay()[0].id, "r-old");
    }

    #[test]
    fn recordings_overlay_follows_range_and_search_changes() {
        let songs = songs();
        let recordings = recordings();
        let mut panel = panel();
        let rows = overlay_rows(&recordings, &songs, "s1", Some("alice"), NOW);
        panel.show_recordings("s1".to_string(), Some("alice".to_string()), rows);

        // The ten-day-old take falls outside the seven-day range.
        assert!(panel.set_range(LeaderboardRange::Days7, &recordings, &songs, NOW));
        assert_eq!(panel.recordings_overlay().len(), 1);
        assert_eq!(panel.recordings_overlay()[0].id, "r-new");

        panel.set_search("zzz".to_string());
        panel.rebuild(&recordings, &songs, NOW);
        assert!(panel.recordings_overlay().is_empty());
    }
}
