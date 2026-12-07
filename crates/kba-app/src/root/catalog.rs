//! Library data owned by the shell: the snapshot, the selected song, the
//! filtered row caches and the playlists.
//!
//! Screens read and write this through the small accessors below, so the
//! id-indexed song lookup lives in one place instead of being repeated per
//! screen.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use kba_core::{LibraryView, PlaylistView, SongStatus, SongView};

/// One row of the virtualised library list. Group headers share the song row
/// height so the whole list can stay a `uniform_list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LibraryRow {
    Header(String),
    Song { index: usize, number: usize },
}

/// How a newly polled library snapshot differs from the current one.
///
/// The distinction matters because the poller publishes a snapshot whenever a
/// song's analysis percent changes, and rebuilding the sorted rows or the
/// leaderboard for that is wasted work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryChange {
    /// The snapshot is identical; the catalog kept the old value.
    None,
    /// Song identity, order or displayed metadata moved.
    Metadata,
    /// Only analysis progress changed. `status_changed` is `false` when just
    /// `analysis_percent` / `analysis_error` / the counters moved.
    StatusOnly { status_changed: bool },
}

impl LibraryChange {
    fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    /// Whether the derived row caches (and the sing rows) must be rebuilt.
    /// Rows only depend on metadata, the Ready filter and the song status, so
    /// percent-only updates can skip them unless the Ready tab is visible.
    pub(crate) fn needs_library_rows(self, ready_tab: bool) -> bool {
        match self {
            Self::None => false,
            Self::Metadata => true,
            Self::StatusOnly { status_changed } => ready_tab || status_changed,
        }
    }

    /// The leaderboard is built from recordings plus song titles/artists, none
    /// of which analysis progress touches.
    pub(crate) fn needs_leaderboard_rows(self) -> bool {
        matches!(self, Self::Metadata)
    }

    /// Selection and the Sing screen follow the snapshot; run for any real
    /// change so a song that just finished analysing becomes playable.
    pub(crate) fn needs_reconcile(self) -> bool {
        !self.is_none()
    }
}

/// A cheap fingerprint of every field [`Catalog::apply_library`] looks at.
///
/// The poller stores this instead of a full [`LibraryView`] clone and only
/// publishes a snapshot when the fingerprint moves.
pub(crate) fn library_signature(view: &LibraryView) -> u64 {
    let mut hasher = DefaultHasher::new();
    view.folder.hash(&mut hasher);
    view.total.hash(&mut hasher);
    view.processed.hash(&mut hasher);
    view.folders.len().hash(&mut hasher);
    for folder in &view.folders {
        folder.path.hash(&mut hasher);
        folder.count.hash(&mut hasher);
    }
    view.songs.len().hash(&mut hasher);
    for song in &view.songs {
        song.id.hash(&mut hasher);
        song.path.hash(&mut hasher);
        song.title.hash(&mut hasher);
        song.artist.hash(&mut hasher);
        song.album.hash(&mut hasher);
        song.album_art.hash(&mut hasher);
        song.duration_ms.hash(&mut hasher);
        status_code(song.status).hash(&mut hasher);
        song.analysis_percent.hash(&mut hasher);
        song.analysis_error.hash(&mut hasher);
    }
    hasher.finish()
}

fn status_code(status: SongStatus) -> u8 {
    match status {
        SongStatus::Unanalyzed => 0,
        SongStatus::Queued => 1,
        SongStatus::Analyzing => 2,
        SongStatus::Ready => 3,
        SongStatus::Failed => 4,
    }
}

fn classify_library(old: &LibraryView, new: &LibraryView) -> LibraryChange {
    if old == new {
        return LibraryChange::None;
    }

    // A different folder list or song set/order invalidates every derived index.
    if old.folder != new.folder || old.folders != new.folders || old.songs.len() != new.songs.len()
    {
        return LibraryChange::Metadata;
    }

    let mut status_changed = false;
    for (old_song, new_song) in old.songs.iter().zip(&new.songs) {
        if old_song.id != new_song.id
            || old_song.path != new_song.path
            || old_song.title != new_song.title
            || old_song.artist != new_song.artist
            || old_song.album != new_song.album
            || old_song.album_art != new_song.album_art
            || old_song.duration_ms != new_song.duration_ms
        {
            return LibraryChange::Metadata;
        }
        status_changed |= old_song.status != new_song.status;
    }

    // Everything left is progress (`status`, percent, error) or the counters.
    LibraryChange::StatusOnly { status_changed }
}

/// The single owner of library data and the derived row caches.
///
/// `index` maps a song id to its position in `library.songs`. It is rebuilt
/// whenever a metadata change reorders or replaces the snapshot; status-only
/// updates keep song identity and order, so the index stays valid.
#[derive(Default)]
pub(crate) struct Catalog {
    library: LibraryView,
    index: HashMap<String, usize>,
    selected: Option<String>,
    rows: Vec<LibraryRow>,
    sing_rows: Vec<usize>,
    playlists: Vec<PlaylistView>,
}

impl Catalog {
    /// Applies a polled snapshot and reports what actually changed.
    ///
    /// The catalog always takes the newest snapshot (even for a status-only
    /// update), so screens reading song fields stay current without a rows
    /// rebuild.
    pub(crate) fn apply_library(&mut self, library: LibraryView) -> LibraryChange {
        let change = classify_library(&self.library, &library);
        if !change.is_none() {
            self.library = library;
            if matches!(change, LibraryChange::Metadata) {
                self.reindex();
            }
        }
        change
    }

    /// Rebuilds the `id -> position` map from the current snapshot.
    ///
    /// The first occurrence wins, matching the old linear `find` in [`song`]
    /// if a snapshot ever contained duplicate ids.
    fn reindex(&mut self) {
        self.index.clear();
        self.index.reserve(self.library.songs.len());
        for (position, song) in self.library.songs.iter().enumerate() {
            self.index.entry(song.id.clone()).or_insert(position);
        }
    }

    pub(crate) fn library(&self) -> &LibraryView {
        &self.library
    }

    pub(crate) fn songs(&self) -> &[SongView] {
        &self.library.songs
    }

    pub(crate) fn selected_id(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub(crate) fn selected_song(&self) -> Option<&SongView> {
        self.selected_id().and_then(|id| self.song(id))
    }

    /// Selects `id`; returns `false` when it was already selected.
    pub(crate) fn select(&mut self, id: String) -> bool {
        if self.selected.as_deref() == Some(id.as_str()) {
            return false;
        }
        self.selected = Some(id);
        true
    }

    /// Clears the selection; returns `false` when nothing was selected.
    pub(crate) fn clear_selection(&mut self) -> bool {
        self.selected.take().is_some()
    }

    pub(crate) fn song(&self, id: &str) -> Option<&SongView> {
        let position = *self.index.get(id)?;
        self.library.songs.get(position)
    }

    pub(crate) fn rows(&self) -> &[LibraryRow] {
        &self.rows
    }

    pub(crate) fn set_rows(&mut self, rows: Vec<LibraryRow>) {
        self.rows = rows;
    }

    pub(crate) fn sing_rows(&self) -> &[usize] {
        &self.sing_rows
    }

    pub(crate) fn set_sing_rows(&mut self, sing_rows: Vec<usize>) {
        self.sing_rows = sing_rows;
    }

    pub(crate) fn playlists(&self) -> &[PlaylistView] {
        &self.playlists
    }

    pub(crate) fn set_playlists(&mut self, playlists: Vec<PlaylistView>) {
        self.playlists = playlists;
    }

    /// Clears the selection when its song is no longer in the library.
    /// Returns `true` when a selection was dropped.
    pub(crate) fn reconcile_selection(&mut self) -> bool {
        let Some(id) = self.selected.as_deref() else {
            return false;
        };
        if self.song(id).is_some() {
            return false;
        }
        self.clear_selection()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str) -> SongView {
        SongView {
            id: id.to_string(),
            title: format!("{id} title"),
            ..SongView::default()
        }
    }

    fn library(ids: &[&str]) -> LibraryView {
        LibraryView {
            folder: "D:/music".to_string(),
            total: ids.len(),
            processed: ids.len(),
            folders: Vec::new(),
            songs: ids.iter().map(|id| song(id)).collect(),
        }
    }

    #[test]
    fn apply_library_reports_only_real_changes() {
        let mut catalog = Catalog::default();
        assert_eq!(
            catalog.apply_library(library(&["s1", "s2"])),
            LibraryChange::Metadata
        );
        assert_eq!(
            catalog.apply_library(library(&["s1", "s2"])),
            LibraryChange::None
        );
        assert_eq!(catalog.songs().len(), 2);
        assert_eq!(catalog.apply_library(library(&[])), LibraryChange::Metadata);
        assert!(catalog.songs().is_empty());
    }

    #[test]
    fn classify_metadata_and_status_only_changes() {
        let base = library(&["s1", "s2"]);

        // Identical snapshots are inert.
        assert_eq!(classify_library(&base, &base), LibraryChange::None);

        // Only progress moved: not metadata.
        let mut percent = base.clone();
        percent.songs[0].analysis_percent = Some(42);
        assert_eq!(
            classify_library(&base, &percent),
            LibraryChange::StatusOnly {
                status_changed: false
            }
        );

        let mut error = base.clone();
        error.songs[1].status = SongStatus::Failed;
        error.songs[1].analysis_error = Some("boom".to_string());
        assert_eq!(
            classify_library(&base, &error),
            LibraryChange::StatusOnly {
                status_changed: true
            }
        );

        // Counters alone are status-only as well.
        let mut counters = base.clone();
        counters.total = 9;
        counters.processed = 1;
        assert_eq!(
            classify_library(&base, &counters),
            LibraryChange::StatusOnly {
                status_changed: false
            }
        );
    }

    #[test]
    fn classify_metadata_fields() {
        let base = library(&["s1", "s2"]);

        let mut renamed = base.clone();
        renamed.songs[0].title = "new title".to_string();
        assert_eq!(classify_library(&base, &renamed), LibraryChange::Metadata);

        let mut moved = base.clone();
        moved.folder = "E:/music".to_string();
        assert_eq!(classify_library(&base, &moved), LibraryChange::Metadata);

        let mut folder_list = base.clone();
        folder_list.folders.push(kba_core::LibraryFolderView {
            path: "D:/music".to_string(),
            count: 2,
        });
        assert_eq!(
            classify_library(&base, &folder_list),
            LibraryChange::Metadata
        );

        let mut reordered = base.clone();
        reordered.songs.swap(0, 1);
        assert_eq!(classify_library(&base, &reordered), LibraryChange::Metadata);

        let mut removed = base.clone();
        removed.songs.pop();
        assert_eq!(classify_library(&base, &removed), LibraryChange::Metadata);

        let mutations: [fn(&mut SongView); 6] = [
            |song| song.artist = "other".to_string(),
            |song| song.album = "other".to_string(),
            |song| song.path = "D:/other.flac".to_string(),
            |song| song.id = "other".to_string(),
            |song| song.duration_ms = 1,
            |song| song.album_art = Some("D:/cover.png".to_string()),
        ];
        for mutate in mutations {
            let mut changed = base.clone();
            mutate(&mut changed.songs[0]);
            assert_eq!(
                classify_library(&base, &changed),
                LibraryChange::Metadata,
                "expected metadata for a display-affecting field"
            );
        }
    }

    #[test]
    fn change_decisions_gate_rows_and_leaderboard() {
        // Nothing changed: no derived view is rebuilt.
        assert!(!LibraryChange::None.needs_reconcile());
        assert!(!LibraryChange::None.needs_library_rows(false));
        assert!(!LibraryChange::None.needs_library_rows(true));
        assert!(!LibraryChange::None.needs_leaderboard_rows());

        // Percent-only: no rows unless the Ready tab is visible, never the
        // leaderboard.
        let percent = LibraryChange::StatusOnly {
            status_changed: false,
        };
        assert!(percent.needs_reconcile());
        assert!(!percent.needs_library_rows(false));
        assert!(percent.needs_library_rows(true));
        assert!(!percent.needs_leaderboard_rows());

        // A real status change refilters rows, but leaderboard rows keep their
        // metadata-derived content.
        let status = LibraryChange::StatusOnly {
            status_changed: true,
        };
        assert!(status.needs_library_rows(false));
        assert!(status.needs_library_rows(true));
        assert!(!status.needs_leaderboard_rows());

        // Metadata invalidates rows and the leaderboard.
        assert!(LibraryChange::Metadata.needs_library_rows(false));
        assert!(LibraryChange::Metadata.needs_leaderboard_rows());
    }

    #[test]
    fn signature_tracks_every_classified_field() {
        let base = library(&["s1", "s2"]);
        let signature = library_signature(&base);
        assert_eq!(signature, library_signature(&base.clone()));

        let mut percent = base.clone();
        percent.songs[0].analysis_percent = Some(10);
        assert_ne!(signature, library_signature(&percent));

        let mut status = base.clone();
        status.songs[0].status = SongStatus::Queued;
        assert_ne!(signature, library_signature(&status));

        let mut metadata = base.clone();
        metadata.songs[1].artist = "other".to_string();
        assert_ne!(signature, library_signature(&metadata));

        let mut counters = base.clone();
        counters.total += 1;
        assert_ne!(signature, library_signature(&counters));

        let mut folder_list = base.clone();
        folder_list.folders.push(kba_core::LibraryFolderView {
            path: "D:/music".to_string(),
            count: 2,
        });
        assert_ne!(signature, library_signature(&folder_list));
    }

    #[test]
    fn status_only_updates_the_catalog_snapshot() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1"]));

        let mut view = catalog.library().clone();
        view.songs[0].status = SongStatus::Analyzing;
        view.songs[0].analysis_percent = Some(55);
        assert_eq!(
            catalog.apply_library(view),
            LibraryChange::StatusOnly {
                status_changed: true
            }
        );
        assert_eq!(catalog.songs()[0].status, SongStatus::Analyzing);
        assert_eq!(catalog.songs()[0].analysis_percent, Some(55));
    }

    #[test]
    fn select_and_clear_selection() {
        let mut catalog = Catalog::default();
        assert_eq!(catalog.selected_id(), None);
        assert!(catalog.select("s1".to_string()));
        assert_eq!(catalog.selected_id(), Some("s1"));
        assert!(!catalog.select("s1".to_string()));
        assert!(catalog.select("s2".to_string()));
        assert_eq!(catalog.selected_id(), Some("s2"));
        assert!(catalog.clear_selection());
        assert!(!catalog.clear_selection());
        assert_eq!(catalog.selected_id(), None);
    }

    #[test]
    fn song_lookup_hits_and_misses() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1", "s2"]));
        assert_eq!(catalog.song("s1").map(|song| song.id.as_str()), Some("s1"));
        assert_eq!(catalog.song("s2").map(|song| song.id.as_str()), Some("s2"));
        assert!(catalog.song("missing").is_none());
    }

    #[test]
    fn song_index_rebuilds_when_the_library_is_replaced() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1", "s2"]));

        // A different song set drops the old ids and indexes the new ones.
        let _ = catalog.apply_library(library(&["s2", "s3"]));
        assert!(catalog.song("s1").is_none());
        assert_eq!(catalog.song("s2").map(|song| song.id.as_str()), Some("s2"));
        assert_eq!(catalog.song("s3").map(|song| song.id.as_str()), Some("s3"));
        assert_eq!(
            catalog.song("s3").map(|song| song.title.as_str()),
            Some("s3 title")
        );

        // Reordering keeps ids resolvable at their new positions.
        let _ = catalog.apply_library(library(&["s3", "s2"]));
        assert_eq!(catalog.song("s2").map(|song| song.id.as_str()), Some("s2"));
        assert_eq!(catalog.song("s3").map(|song| song.id.as_str()), Some("s3"));
    }

    #[test]
    fn status_only_updates_keep_the_song_index() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1", "s2"]));

        let mut view = catalog.library().clone();
        view.songs[1].status = SongStatus::Analyzing;
        view.songs[1].analysis_percent = Some(30);
        assert_eq!(
            catalog.apply_library(view),
            LibraryChange::StatusOnly {
                status_changed: true
            }
        );

        let song = catalog
            .song("s2")
            .expect("index survives a status-only update");
        assert_eq!(song.id, "s2");
        assert_eq!(song.status, SongStatus::Analyzing);
        assert_eq!(song.analysis_percent, Some(30));
        assert!(catalog.song("s1").is_some());
        assert!(catalog.song("missing").is_none());
    }

    #[test]
    fn selected_song_follows_the_library() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1"]));
        catalog.select("s1".to_string());
        assert_eq!(
            catalog.selected_song().map(|song| song.id.as_str()),
            Some("s1")
        );

        // Replacing the snapshot does not clear the id; reconcile does.
        let _ = catalog.apply_library(library(&["s2"]));
        assert_eq!(catalog.selected_id(), Some("s1"));
        assert!(catalog.selected_song().is_none());
    }

    #[test]
    fn reconcile_clears_a_selection_removed_from_the_library() {
        let mut catalog = Catalog::default();
        let _ = catalog.apply_library(library(&["s1", "s2"]));
        catalog.select("s1".to_string());
        assert!(!catalog.reconcile_selection());
        assert_eq!(catalog.selected_id(), Some("s1"));

        let _ = catalog.apply_library(library(&["s2"]));
        assert!(catalog.reconcile_selection());
        assert_eq!(catalog.selected_id(), None);
        assert!(!catalog.reconcile_selection());
    }

    #[test]
    fn playlists_are_replaced_whole() {
        let mut catalog = Catalog::default();
        assert!(catalog.playlists().is_empty());
        catalog.set_playlists(vec![PlaylistView {
            id: "p1".to_string(),
            name: "Road trip".to_string(),
            song_ids: vec!["s1".to_string()],
        }]);
        assert_eq!(catalog.playlists().len(), 1);
        assert_eq!(catalog.playlists()[0].name, "Road trip");
        catalog.set_playlists(Vec::new());
        assert!(catalog.playlists().is_empty());
    }

    #[test]
    fn rows_and_sing_rows_round_trip() {
        let mut catalog = Catalog::default();
        assert!(catalog.rows().is_empty());
        assert!(catalog.sing_rows().is_empty());

        catalog.set_rows(vec![
            LibraryRow::Header("artist".to_string()),
            LibraryRow::Song {
                index: 0,
                number: 1,
            },
        ]);
        catalog.set_sing_rows(vec![0, 2]);
        assert_eq!(catalog.rows().len(), 2);
        assert_eq!(catalog.sing_rows(), &[0, 2]);
        assert_eq!(
            catalog.rows()[1],
            LibraryRow::Song {
                index: 0,
                number: 1
            }
        );

        catalog.set_rows(Vec::new());
        catalog.set_sing_rows(Vec::new());
        assert!(catalog.rows().is_empty());
        assert!(catalog.sing_rows().is_empty());
    }

    #[test]
    fn empty_catalog_is_inert() {
        let mut catalog = Catalog::default();
        assert!(catalog.songs().is_empty());
        assert_eq!(catalog.library().folder, "");
        assert_eq!(catalog.selected_id(), None);
        assert!(catalog.selected_song().is_none());
        assert!(catalog.song("anything").is_none());
        assert!(!catalog.reconcile_selection());
        assert!(!catalog.clear_selection());
        assert_eq!(
            catalog.apply_library(LibraryView::default()),
            LibraryChange::None
        );
    }
}
