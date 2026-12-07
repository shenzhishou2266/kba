//! Library browser state: search tabs, playlists, queue and the in-page
//! preview card.
//!
//! This module owns the state and the pure transitions. Audio playback,
//! requests, file dialogs and status messages stay in `RootView`, which
//! delegates here for anything that only moves state around.

use std::collections::{HashMap, HashSet};

use gpui::{Entity, ScrollHandle, UniformListScrollHandle, point, px};
use kba_core::{LyricSegment, SongStatus};

use crate::play_queue::PlayQueue;
use crate::text_input::TextInput;

use super::ScrollDrag;
use super::catalog::{Catalog, LibraryRow};
use super::overlay_host::{OverlayHost, OverlayId};
use super::screens::kit::{display_album, display_artist};
use super::screens::library::SongMenu;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibraryTab {
    #[default]
    All,
    Artists,
    Albums,
    Ready,
}

/// Outcome of asking the browser to queue a song next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueueSongNext {
    /// The song is not in the library snapshot anymore.
    Missing,
    /// The snapshot exists but has no playable path.
    NoPath,
    /// It was already in the queue; carries the title for the status text.
    AlreadyQueued(String),
    /// It was appended; carries the title for the status text.
    Added(String),
}

/// Outcome of the two-step inline playlist deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaylistDelete {
    /// Nothing is selected, so there is nothing to arm.
    Missing,
    /// The first click only armed the confirmation.
    Armed,
    /// The confirmation click cleared the state; the caller sends the request.
    Confirmed(String),
}

/// State owned by the Library screen and the Sing picker.
pub(crate) struct LibraryBrowser {
    pub(crate) library_sidebar_open: bool,
    pub(crate) library_lyrics: Vec<LyricSegment>,
    pub(crate) library_lyrics_for: Option<String>,
    pub(crate) library_card_open: bool,
    pub(crate) library_playback_song: Option<String>,
    pub(crate) enqueuing: bool,
    pub(crate) picking_folder: bool,
    pub(crate) scanning_request: bool,

    pub(crate) library_tab: LibraryTab,
    pub(crate) search_input: Option<Entity<TextInput>>,
    pub(crate) search_query: String,
    pub(crate) selected_playlist: Option<String>,
    pub(crate) playlist_input: Option<Entity<TextInput>>,
    pub(crate) confirm_delete_playlist: Option<String>,
    pub(crate) rename_playlist_id: Option<String>,
    pub(crate) rename_playlist_input: Option<Entity<TextInput>>,
    pub(crate) rename_playlist_focus_pending: bool,
    pub(crate) playlist_rename_pending: bool,
    pub(crate) library_scroll: UniformListScrollHandle,
    pub(crate) sing_scroll: UniformListScrollHandle,
    pub(crate) queue_scroll: UniformListScrollHandle,
    pub(crate) scroll_drag: Option<ScrollDrag>,
    pub(crate) song_menu: Option<SongMenu>,
    pub(crate) queue: PlayQueue,
    pub(crate) queue_open: bool,
}

impl Default for LibraryBrowser {
    fn default() -> Self {
        Self {
            library_sidebar_open: true,
            library_lyrics: Vec::new(),
            library_lyrics_for: None,
            library_card_open: false,
            library_playback_song: None,
            enqueuing: false,
            picking_folder: false,
            scanning_request: false,

            library_tab: LibraryTab::All,
            search_input: None,
            search_query: String::new(),
            selected_playlist: None,
            playlist_input: None,
            confirm_delete_playlist: None,
            rename_playlist_id: None,
            rename_playlist_input: None,
            rename_playlist_focus_pending: false,
            playlist_rename_pending: false,
            library_scroll: UniformListScrollHandle::new(),
            sing_scroll: UniformListScrollHandle::new(),
            queue_scroll: UniformListScrollHandle::new(),
            scroll_drag: None,
            song_menu: None,
            queue: PlayQueue::new(),
            queue_open: false,
        }
    }
}

impl LibraryBrowser {
    pub(crate) fn toggle_library_sidebar(&mut self) {
        self.library_sidebar_open = !self.library_sidebar_open;
    }

    /// Selects a tab and drops any playlist filter. Returns `false` when the
    /// request would not change anything (same tab, no playlist selected).
    pub(crate) fn set_library_tab(&mut self, tab: LibraryTab, catalog: &mut Catalog) -> bool {
        if self.library_tab == tab && self.selected_playlist.is_none() {
            return false;
        }
        self.library_tab = tab;
        self.selected_playlist = None;
        self.confirm_delete_playlist = None;
        self.rebuild_library_rows(catalog);
        self.reset_library_scroll();
        true
    }

    /// Applies a new search text. Returns `false` when it did not change.
    pub(crate) fn set_search(&mut self, query: String, catalog: &mut Catalog) -> bool {
        if query == self.search_query {
            return false;
        }
        self.search_query = query;
        self.rebuild_library_rows(catalog);
        self.reset_library_scroll();
        true
    }

    /// Clears the applied query. The caller clears the text input entity.
    pub(crate) fn clear_search(&mut self, catalog: &mut Catalog) {
        self.search_query.clear();
        self.rebuild_library_rows(catalog);
    }

    pub(crate) fn library_scroll_handle(&self) -> ScrollHandle {
        self.library_scroll.0.borrow().base_handle.clone()
    }

    pub(crate) fn queue_scroll_handle(&self) -> ScrollHandle {
        self.queue_scroll.0.borrow().base_handle.clone()
    }

    fn reset_library_scroll(&self) {
        self.library_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    // ─── Playlist state transitions ──────────────────────────────────

    /// Clears the competing inline editors before the caller installs the
    /// "new playlist" text input.
    pub(crate) fn begin_create_playlist(&mut self, overlays: &mut OverlayHost) {
        self.confirm_delete_playlist = None;
        self.rename_playlist_id = None;
        self.rename_playlist_input = None;
        self.rename_playlist_focus_pending = false;
        overlays.close(OverlayId::PlaylistRename);
    }

    pub(crate) fn cancel_create_playlist(&mut self) {
        self.playlist_input = None;
    }

    /// Installs the rename target before the caller creates the text input.
    pub(crate) fn begin_rename_playlist(&mut self, id: String) {
        self.rename_playlist_id = Some(id);
        self.rename_playlist_focus_pending = true;
        self.playlist_input = None;
        self.confirm_delete_playlist = None;
    }

    pub(crate) fn cancel_rename_playlist(&mut self, overlays: &mut OverlayHost) {
        self.rename_playlist_id = None;
        self.rename_playlist_input = None;
        self.rename_playlist_focus_pending = false;
        overlays.close(OverlayId::PlaylistRename);
    }

    /// Called after a new-playlist name was validated and the request started.
    pub(crate) fn commit_new_playlist(&mut self) {
        self.playlist_input = None;
    }

    /// Called after a rename was validated and the request started.
    pub(crate) fn commit_rename_playlist(&mut self, overlays: &mut OverlayHost) {
        self.rename_playlist_id = None;
        self.rename_playlist_input = None;
        self.rename_playlist_focus_pending = false;
        self.playlist_rename_pending = true;
        overlays.close(OverlayId::PlaylistRename);
    }

    pub(crate) fn select_playlist(
        &mut self,
        id: Option<String>,
        catalog: &mut Catalog,
        overlays: &mut OverlayHost,
    ) {
        self.selected_playlist = id;
        self.confirm_delete_playlist = None;
        self.rename_playlist_id = None;
        self.rename_playlist_input = None;
        self.rename_playlist_focus_pending = false;
        self.library_tab = LibraryTab::All;
        self.rebuild_library_rows(catalog);
        self.reset_library_scroll();
        overlays.close(OverlayId::PlaylistRename);
    }

    /// First call arms the inline confirmation; the second clears the state
    /// and returns the id the caller should delete.
    pub(crate) fn delete_selected_playlist(
        &mut self,
        catalog: &mut Catalog,
        overlays: &mut OverlayHost,
    ) -> PlaylistDelete {
        let Some(id) = self.selected_playlist.clone() else {
            return PlaylistDelete::Missing;
        };
        if self.confirm_delete_playlist.as_deref() != Some(id.as_str()) {
            self.confirm_delete_playlist = Some(id);
            return PlaylistDelete::Armed;
        }

        self.confirm_delete_playlist = None;
        self.selected_playlist = None;
        self.rename_playlist_id = None;
        self.rename_playlist_input = None;
        self.rename_playlist_focus_pending = false;
        self.rebuild_library_rows(catalog);
        overlays.close(OverlayId::PlaylistRename);
        PlaylistDelete::Confirmed(id)
    }

    // ─── Queue ───────────────────────────────────────────────────────

    pub(crate) fn toggle_queue(&mut self, overlays: &mut OverlayHost) {
        self.song_menu = None;
        overlays.close(OverlayId::SongMenu);
        self.queue_open = !self.queue_open;
        if self.queue_open {
            overlays.open(OverlayId::Queue);
        } else {
            overlays.close(OverlayId::Queue);
        }
    }

    pub(crate) fn remove_queue_item(&mut self, index: usize) -> bool {
        self.queue.remove(index)
    }

    pub(crate) fn clear_queue(&mut self) {
        self.queue.clear();
        self.queue_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    pub(crate) fn move_queue_item_to(&mut self, source: usize, target: usize) -> bool {
        self.queue.move_to(source, target)
    }

    /// Queues a library song right after the current one. The caller renders
    /// the status text from the returned outcome.
    pub(crate) fn queue_song_next(
        &mut self,
        id: &str,
        catalog: &Catalog,
        overlays: &mut OverlayHost,
    ) -> QueueSongNext {
        let Some(song) = catalog.song(id) else {
            return QueueSongNext::Missing;
        };
        if song.path.is_empty() {
            return QueueSongNext::NoPath;
        }
        let title = song.title.clone();
        self.song_menu = None;
        overlays.close(OverlayId::SongMenu);
        if !self.queue.enqueue(id.to_string()) {
            return QueueSongNext::AlreadyQueued(title);
        }
        if self.library_playback_song.as_deref() == Some(id) {
            self.queue.set_current_to_id(id);
        }
        QueueSongNext::Added(title)
    }

    // ─── Preview card ────────────────────────────────────────────────

    pub(crate) fn close_player_card(&mut self) {
        self.library_card_open = false;
        self.library_playback_song = None;
        self.queue.clear_items();
    }

    // ─── Row caches ──────────────────────────────────────────────────

    /// Rebuilds the flat, pre-sorted row list used by the virtualised library.
    /// Rendering must never sort the whole library per frame.
    pub(crate) fn rebuild_library_rows(&mut self, catalog: &mut Catalog) {
        let query = self.search_query.to_lowercase();
        // Build the playlist lookups once: membership for the filter and
        // position for the sort, so filtering/sorting stays O(n + m) instead
        // of scanning the playlist per song. The first occurrence wins, which
        // matches the old `position` lookup for duplicate ids.
        let playlist_filter = self
            .selected_playlist
            .as_deref()
            .and_then(|id| {
                catalog
                    .playlists()
                    .iter()
                    .find(|playlist| playlist.id == id)
            })
            .map(|playlist| {
                let mut members = HashSet::with_capacity(playlist.song_ids.len());
                let mut positions = HashMap::with_capacity(playlist.song_ids.len());
                for (position, id) in playlist.song_ids.iter().enumerate() {
                    members.insert(id.as_str());
                    positions.entry(id.as_str()).or_insert(position);
                }
                (members, positions)
            });
        let songs = catalog.songs();
        let mut order: Vec<usize> = songs
            .iter()
            .enumerate()
            .filter(|(_, song)| {
                let tab_ok = playlist_filter.is_some()
                    || self.library_tab != LibraryTab::Ready
                    || song.status == SongStatus::Ready;
                let playlist_ok = playlist_filter
                    .as_ref()
                    .is_none_or(|(members, _)| members.contains(song.id.as_str()));
                let search_ok = query.is_empty()
                    || song.title.to_lowercase().contains(&query)
                    || song.artist.to_lowercase().contains(&query)
                    || song.album.to_lowercase().contains(&query);
                tab_ok && playlist_ok && search_ok
            })
            .map(|(index, _)| index)
            .collect();

        if let Some((_, positions)) = playlist_filter.as_ref() {
            order.sort_by_key(|&index| {
                positions
                    .get(songs[index].id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        } else {
            match self.library_tab {
                LibraryTab::All | LibraryTab::Ready => {
                    order.sort_by_cached_key(|&index| songs[index].title.to_lowercase());
                }
                LibraryTab::Artists => {
                    order.sort_by_cached_key(|&index| {
                        let song = &songs[index];
                        (
                            song.artist.to_lowercase(),
                            song.album.to_lowercase(),
                            song.title.to_lowercase(),
                        )
                    });
                }
                LibraryTab::Albums => {
                    order.sort_by_cached_key(|&index| {
                        let song = &songs[index];
                        (
                            song.album.to_lowercase(),
                            song.artist.to_lowercase(),
                            song.title.to_lowercase(),
                        )
                    });
                }
            }
        }

        let mut rows = Vec::with_capacity(order.len());
        if playlist_filter.is_none()
            && matches!(self.library_tab, LibraryTab::Artists | LibraryTab::Albums)
        {
            let mut last_group: Option<String> = None;
            for (number, index) in order.into_iter().enumerate() {
                let song = &songs[index];
                let group = if self.library_tab == LibraryTab::Artists {
                    display_artist(song)
                } else {
                    display_album(song)
                };
                if last_group.as_deref() != Some(group.as_str()) {
                    rows.push(LibraryRow::Header(group.clone()));
                    last_group = Some(group);
                }
                rows.push(LibraryRow::Song {
                    index,
                    number: number + 1,
                });
            }
        } else {
            rows.extend(
                order
                    .into_iter()
                    .enumerate()
                    .map(|(number, index)| LibraryRow::Song {
                        index,
                        number: number + 1,
                    }),
            );
        }

        catalog.set_rows(rows);
        self.rebuild_sing_rows(catalog);
    }

    /// The Sing picker only lists analysed songs, sorted by title.
    pub(crate) fn rebuild_sing_rows(&self, catalog: &mut Catalog) {
        let songs = catalog.songs();
        let mut sing_rows: Vec<usize> = songs
            .iter()
            .enumerate()
            .filter(|(_, song)| song.status == SongStatus::Ready)
            .map(|(index, _)| index)
            .collect();
        sing_rows.sort_by_cached_key(|&index| songs[index].title.to_lowercase());
        catalog.set_sing_rows(sing_rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kba_core::{LibraryView, PlaylistView, SongStatus, SongView};

    fn song(id: &str, title: &str, artist: &str, album: &str, status: SongStatus) -> SongView {
        SongView {
            id: id.to_string(),
            path: format!("D:/music/{id}.flac"),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            status,
            ..SongView::default()
        }
    }

    fn library(songs: Vec<SongView>) -> LibraryView {
        LibraryView {
            folder: "D:/music".to_string(),
            total: songs.len(),
            processed: songs.len(),
            folders: Vec::new(),
            songs,
        }
    }

    fn populated_catalog() -> Catalog {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(vec![
            song("s1", "Alpha", "Alice", "First", SongStatus::Ready),
            song("s2", "Bravo", "Bob", "Second", SongStatus::Ready),
            song("s3", "Charlie", "Alice", "Second", SongStatus::Queued),
        ]));
        catalog
    }

    fn row_ids(catalog: &Catalog) -> Vec<String> {
        catalog
            .rows()
            .iter()
            .filter_map(|row| match row {
                LibraryRow::Song { index, .. } => Some(catalog.songs()[*index].id.clone()),
                LibraryRow::Header(_) => None,
            })
            .collect()
    }

    #[test]
    fn tabs_rebuild_rows_and_sing_rows() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = populated_catalog();
        browser.rebuild_library_rows(&mut catalog);
        assert_eq!(row_ids(&catalog), ["s1", "s2", "s3"]);
        // Sing rows only contain analysed songs.
        assert_eq!(
            catalog
                .sing_rows()
                .iter()
                .map(|index| catalog.songs()[*index].id.as_str())
                .collect::<Vec<_>>(),
            ["s1", "s2"]
        );

        // Artists tab inserts group headers and keeps artist/album/title order.
        assert!(browser.set_library_tab(LibraryTab::Artists, &mut catalog));
        assert!(matches!(
            catalog.rows().first(),
            Some(LibraryRow::Header(group)) if group == "Alice"
        ));
        assert_eq!(row_ids(&catalog), ["s1", "s3", "s2"]);

        // Ready tab drops the queued song.
        assert!(browser.set_library_tab(LibraryTab::Ready, &mut catalog));
        assert_eq!(row_ids(&catalog), ["s1", "s2"]);

        // Re-selecting the same tab is a no-op.
        assert!(!browser.set_library_tab(LibraryTab::Ready, &mut catalog));
    }

    #[test]
    fn search_matches_title_artist_and_album() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = populated_catalog();

        assert!(browser.set_search("bravo".to_string(), &mut catalog));
        assert_eq!(row_ids(&catalog), ["s2"]);

        assert!(browser.set_search("alice".to_string(), &mut catalog));
        assert_eq!(row_ids(&catalog), ["s1", "s3"]);

        assert!(browser.set_search("second".to_string(), &mut catalog));
        assert_eq!(row_ids(&catalog), ["s2", "s3"]);

        // Unchanged query reports false and leaves rows alone.
        assert!(!browser.set_search("second".to_string(), &mut catalog));

        browser.clear_search(&mut catalog);
        assert_eq!(row_ids(&catalog), ["s1", "s2", "s3"]);
    }

    #[test]
    fn playlist_selection_filters_in_playlist_order() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = populated_catalog();
        catalog.set_playlists(vec![PlaylistView {
            id: "p1".to_string(),
            name: "Favourites".to_string(),
            song_ids: vec!["s3".to_string(), "s1".to_string()],
        }]);

        browser.select_playlist(
            Some("p1".to_string()),
            &mut catalog,
            &mut OverlayHost::new(),
        );
        assert_eq!(row_ids(&catalog), ["s3", "s1"]);
        assert_eq!(browser.library_tab, LibraryTab::All);

        browser.select_playlist(None, &mut catalog, &mut OverlayHost::new());
        assert_eq!(row_ids(&catalog), ["s1", "s2", "s3"]);
    }

    #[test]
    fn playlist_filter_uses_membership_and_order_lookups() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = populated_catalog();
        catalog.set_playlists(vec![PlaylistView {
            id: "p1".to_string(),
            name: "Favourites".to_string(),
            // Unknown ids are ignored and a repeated id keeps its first
            // position, as the old `position` scan did.
            song_ids: vec![
                "s3".to_string(),
                "s1".to_string(),
                "missing".to_string(),
                "s3".to_string(),
            ],
        }]);

        browser.select_playlist(
            Some("p1".to_string()),
            &mut catalog,
            &mut OverlayHost::new(),
        );
        assert_eq!(row_ids(&catalog), ["s3", "s1"]);

        // Search still narrows within the playlist.
        browser.set_search("alpha".to_string(), &mut catalog);
        assert_eq!(row_ids(&catalog), ["s1"]);
        browser.clear_search(&mut catalog);
        assert_eq!(row_ids(&catalog), ["s3", "s1"]);

        // An empty playlist has no member rows.
        catalog.set_playlists(vec![PlaylistView {
            id: "p1".to_string(),
            name: "Favourites".to_string(),
            song_ids: Vec::new(),
        }]);
        browser.rebuild_library_rows(&mut catalog);
        assert!(catalog.rows().is_empty());
    }

    #[test]
    fn queue_remove_move_and_clear() {
        let mut browser = LibraryBrowser::default();
        browser.toggle_queue(&mut OverlayHost::new());
        assert!(browser.queue_open);
        browser.toggle_queue(&mut OverlayHost::new());
        assert!(!browser.queue_open);

        browser.queue.enqueue("a".to_string());
        browser.queue.enqueue("b".to_string());
        browser.queue.enqueue("c".to_string());
        assert!(browser.remove_queue_item(1));
        assert!(!browser.remove_queue_item(9));
        assert_eq!(browser.queue.items(), ["a", "c"]);

        assert!(browser.move_queue_item_to(1, 0));
        assert_eq!(browser.queue.items(), ["c", "a"]);

        browser.clear_queue();
        assert!(browser.queue.is_empty());
    }

    #[test]
    fn queue_song_next_reports_each_outcome() {
        let mut browser = LibraryBrowser::default();
        let catalog = populated_catalog();

        assert_eq!(
            browser.queue_song_next("missing", &catalog, &mut OverlayHost::new()),
            QueueSongNext::Missing
        );

        let mut empty_path = populated_catalog();
        let mut view = empty_path.library().clone();
        view.songs[0].path.clear();
        let _ = empty_path.apply_library(view);
        assert_eq!(
            browser.queue_song_next("s1", &empty_path, &mut OverlayHost::new()),
            QueueSongNext::NoPath
        );

        assert_eq!(
            browser.queue_song_next("s1", &catalog, &mut OverlayHost::new()),
            QueueSongNext::Added("Alpha".to_string())
        );
        assert_eq!(
            browser.queue_song_next("s1", &catalog, &mut OverlayHost::new()),
            QueueSongNext::AlreadyQueued("Alpha".to_string())
        );
        assert_eq!(browser.queue.items(), ["s1"]);
    }

    #[test]
    fn queue_song_next_marks_the_preview_song_current() {
        let mut browser = LibraryBrowser::default();
        let catalog = populated_catalog();
        browser.library_playback_song = Some("s2".to_string());
        browser.queue.enqueue("s1".to_string());

        browser.queue_song_next("s2", &catalog, &mut OverlayHost::new());
        assert_eq!(browser.queue.current(), Some("s2"));
    }

    #[test]
    fn create_and_rename_playlist_state_transitions() {
        let mut browser = LibraryBrowser::default();
        browser.selected_playlist = Some("p1".to_string());
        browser.confirm_delete_playlist = Some("p1".to_string());
        browser.rename_playlist_id = Some("p1".to_string());
        browser.rename_playlist_focus_pending = true;

        browser.begin_create_playlist(&mut OverlayHost::new());
        assert!(browser.confirm_delete_playlist.is_none());
        assert!(browser.rename_playlist_id.is_none());
        assert!(!browser.rename_playlist_focus_pending);
        browser.cancel_create_playlist();
        assert!(browser.playlist_input.is_none());

        browser.begin_rename_playlist("p1".to_string());
        assert_eq!(browser.rename_playlist_id.as_deref(), Some("p1"));
        assert!(browser.rename_playlist_focus_pending);

        browser.cancel_rename_playlist(&mut OverlayHost::new());
        assert!(browser.rename_playlist_id.is_none());
        assert!(!browser.rename_playlist_focus_pending);

        browser.begin_rename_playlist("p1".to_string());
        browser.commit_rename_playlist(&mut OverlayHost::new());
        assert!(browser.rename_playlist_id.is_none());
        assert!(browser.playlist_rename_pending);
    }

    #[test]
    fn delete_playlist_arms_then_confirms() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = populated_catalog();
        catalog.set_playlists(vec![PlaylistView {
            id: "p1".to_string(),
            name: "Favourites".to_string(),
            song_ids: vec!["s1".to_string()],
        }]);

        assert_eq!(
            browser.delete_selected_playlist(&mut catalog, &mut OverlayHost::new()),
            PlaylistDelete::Missing
        );

        browser.select_playlist(
            Some("p1".to_string()),
            &mut catalog,
            &mut OverlayHost::new(),
        );
        assert_eq!(
            browser.delete_selected_playlist(&mut catalog, &mut OverlayHost::new()),
            PlaylistDelete::Armed
        );
        assert_eq!(browser.confirm_delete_playlist.as_deref(), Some("p1"));
        assert_eq!(browser.selected_playlist.as_deref(), Some("p1"));

        assert_eq!(
            browser.delete_selected_playlist(&mut catalog, &mut OverlayHost::new()),
            PlaylistDelete::Confirmed("p1".to_string())
        );
        assert!(browser.confirm_delete_playlist.is_none());
        assert!(browser.selected_playlist.is_none());
        // Rows fall back to the full library.
        assert_eq!(row_ids(&catalog), ["s1", "s2", "s3"]);
    }

    #[test]
    fn empty_library_has_no_rows_and_no_selection_is_inert() {
        let mut browser = LibraryBrowser::default();
        let mut catalog = Catalog::default();
        browser.rebuild_library_rows(&mut catalog);
        assert!(catalog.rows().is_empty());
        assert!(catalog.sing_rows().is_empty());

        browser.select_playlist(None, &mut catalog, &mut OverlayHost::new());
        assert!(catalog.rows().is_empty());
    }
}
