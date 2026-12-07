//! Leaderboard aggregation over saved recordings.
//!
//! Pure domain logic: the UI supplies the current library and the saved takes
//! together with the active filters, and only renders the returned rows. No
//! GPUI, clock or filesystem access lives here; `now` is passed in by caller.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::rc::Rc;

use crate::scoring::percentage_bp;
use crate::{RecordingView, SongView};

const DAY_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeaderboardRange {
    #[default]
    All,
    Days7,
    Days30,
}

impl LeaderboardRange {
    /// Records older than this (in whole unix seconds) are excluded.
    pub fn cutoff(self, now_unix_secs: u64) -> u64 {
        match self {
            Self::All => 0,
            Self::Days7 => now_unix_secs.saturating_sub(7 * DAY_SECS),
            Self::Days30 => now_unix_secs.saturating_sub(30 * DAY_SECS),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaderboardFilter {
    /// Only takes saved by this profile, when set.
    pub profile: Option<String>,
    pub range: LeaderboardRange,
    /// Search text matched case-insensitively against title, artist, album
    /// and profile. Callers may pass it already lowercased.
    pub query: String,
    /// Song whose per-profile rows should be built.
    pub selected_song: Option<String>,
    /// Unix seconds used to resolve `range` into a cutoff.
    pub now_unix_secs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaderboardOverallRow {
    pub rank: usize,
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub best_points: u32,
    pub best_max_points: u32,
    pub best_percentage_bp: u16,
    pub plays: usize,
    pub best_profile: String,
    pub last_played: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaderboardSongRow {
    pub rank: usize,
    pub profile: String,
    pub points: u32,
    pub max_points: u32,
    pub percentage_bp: u16,
    pub plays: usize,
    pub last_played: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaderboardHistoryRow {
    pub recording_id: String,
    pub played_at: u64,
    pub profile: String,
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub points: u32,
    pub max_points: u32,
    pub percentage_bp: u16,
    pub scoring_version: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaderboardView {
    pub overall: Vec<LeaderboardOverallRow>,
    pub song: Vec<LeaderboardSongRow>,
    pub history: Vec<LeaderboardHistoryRow>,
}

struct OverallAccum {
    title: String,
    artist: String,
    best_points: u32,
    best_max_points: u32,
    best_percentage_bp: u16,
    best_at: u64,
    best_profile: String,
    plays: usize,
    last_played: u64,
}

#[derive(Default)]
struct SongAccum {
    points: u32,
    max_points: u32,
    percentage_bp: u16,
    best_at: u64,
    plays: usize,
    last_played: u64,
}

/// Song metadata indexed by id, used to resolve display fields and search text.
struct SongCatalog<'a> {
    songs: HashMap<&'a str, SongAttributes<'a>>,
    /// Memoized [`ResolvedSong`]s for ids present in `songs`. Recordings whose
    /// song is missing are resolved per recording, since their own fallback
    /// title and artist may differ even when the id is the same.
    resolved: RefCell<HashMap<&'a str, Rc<ResolvedSong>>>,
}

#[derive(Clone, Copy)]
struct SongAttributes<'a> {
    title: &'a str,
    artist: &'a str,
    album: &'a str,
}

/// Display fields of the song a recording belongs to, resolved with the same
/// fallback rules everywhere.
struct ResolvedSong {
    title: String,
    artist: String,
    album: String,
}

impl<'a> SongCatalog<'a> {
    fn new(songs: &'a [SongView]) -> Self {
        let songs = songs
            .iter()
            .map(|song| {
                (
                    song.id.as_str(),
                    SongAttributes {
                        title: song.title.as_str(),
                        artist: song.artist.as_str(),
                        album: song.album.as_str(),
                    },
                )
            })
            .collect();
        Self {
            songs,
            resolved: RefCell::new(HashMap::new()),
        }
    }

    fn resolve(&self, recording: &RecordingView) -> Rc<ResolvedSong> {
        let cached = self
            .resolved
            .borrow()
            .get(recording.song_id.as_str())
            .cloned();
        if let Some(cached) = cached {
            return cached;
        }

        match self.songs.get_key_value(recording.song_id.as_str()) {
            Some((song_id, song)) => {
                let resolved = Rc::new(ResolvedSong {
                    title: song.title.to_string(),
                    artist: song.artist.to_string(),
                    album: song.album.to_string(),
                });
                self.resolved
                    .borrow_mut()
                    .insert(*song_id, Rc::clone(&resolved));
                resolved
            }
            // Unknown songs keep the original per-recording fallback: a shared
            // id does not imply a shared title/artist here.
            None => Rc::new(ResolvedSong {
                title: if recording.title.trim().is_empty() {
                    unknown_song_title(&recording.song_id)
                } else {
                    recording.title.clone()
                },
                artist: recording.artist.clone(),
                album: String::new(),
            }),
        }
    }
}

/// Narrowing shared by [`build`] and the focused queries: the take must fall
/// inside the time range, belong to the requested profile when one is set, and
/// match the already-lowercased search text when it is not empty.
struct RecordingScope<'a> {
    profile: Option<&'a str>,
    cutoff: u64,
    query: &'a str,
    /// Reused between recordings so a non-empty query does not allocate a new
    /// joined/lowercased string for every take.
    scratch: RefCell<String>,
}

/// Writes a string lowercased without allocating, so [`RecordingScope`] can
/// build its per-take search text in one reused buffer.
struct Lowercase<'a>(&'a str);

impl std::fmt::Display for Lowercase<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for ch in self.0.chars() {
            for lower in ch.to_lowercase() {
                formatter.write_char(lower)?;
            }
        }
        Ok(())
    }
}

impl<'a> RecordingScope<'a> {
    fn new(profile: Option<&'a str>, cutoff: u64, query: &'a str) -> Self {
        Self {
            profile,
            cutoff,
            query,
            scratch: RefCell::new(String::new()),
        }
    }

    fn keeps(&self, recording: &RecordingView) -> bool {
        recording.created_unix_ms / 1000 >= self.cutoff
            && self
                .profile
                .is_none_or(|profile| recording.profile == profile)
    }

    fn matches_query(&self, song: &ResolvedSong, recording: &RecordingView) -> bool {
        if self.query.is_empty() {
            return true;
        }
        let mut scratch = self.scratch.borrow_mut();
        let buffer = &mut *scratch;
        // Same fields and "space-joined, then lowercased" semantics as the
        // previous `format!(...).to_lowercase()`, without per-take allocations.
        buffer.clear();
        write!(
            buffer,
            "{} {} {} {}",
            Lowercase(&song.title),
            Lowercase(&song.artist),
            Lowercase(&song.album),
            Lowercase(&recording.profile),
        )
        .expect("writing to a String cannot fail");
        buffer.contains(self.query)
    }
}

/// Folds one take into a profile's aggregate for a single song.
fn apply_song_take(entry: &mut SongAccum, points: u32, max_points: u32, played_at: u64) {
    let percentage = percentage_bp(points, max_points);
    let first = entry.plays == 0;
    entry.plays += 1;
    entry.last_played = entry.last_played.max(played_at);
    let better = points > entry.points
        || (points == entry.points && percentage > entry.percentage_bp)
        || (points == entry.points
            && percentage == entry.percentage_bp
            && played_at > entry.best_at);
    if first || better {
        entry.points = points;
        entry.max_points = max_points;
        entry.percentage_bp = percentage;
        entry.best_at = played_at;
    }
}

/// Ranks per-profile aggregates: best points first, then percentage, then most
/// recent take, then profile name, so equal takes always resolve the same way.
fn rank_song_rows(accumulated: HashMap<String, SongAccum>) -> Vec<LeaderboardSongRow> {
    let mut rows: Vec<LeaderboardSongRow> = accumulated
        .into_iter()
        .map(|(profile, entry)| LeaderboardSongRow {
            rank: 0,
            profile,
            points: entry.points,
            max_points: entry.max_points,
            percentage_bp: entry.percentage_bp,
            plays: entry.plays,
            last_played: entry.last_played,
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .points
            .cmp(&left.points)
            .then_with(|| right.percentage_bp.cmp(&left.percentage_bp))
            .then_with(|| right.last_played.cmp(&left.last_played))
            .then_with(|| left.profile.cmp(&right.profile))
    });
    for (index, row) in rows.iter_mut().enumerate() {
        row.rank = index + 1;
    }
    rows
}

pub fn build(
    recordings: &[RecordingView],
    songs_list: &[SongView],
    filter: &LeaderboardFilter,
) -> LeaderboardView {
    let catalog = SongCatalog::new(songs_list);
    let query = filter.query.to_lowercase();
    let scope = RecordingScope::new(
        filter.profile.as_deref(),
        filter.range.cutoff(filter.now_unix_secs),
        &query,
    );

    let mut overall: HashMap<String, OverallAccum> = HashMap::new();
    let mut song_accum: HashMap<String, SongAccum> = HashMap::new();
    let mut history = Vec::new();

    for recording in recordings {
        if !scope.keeps(recording) || recording.max_points == 0 {
            continue;
        }
        let song = catalog.resolve(recording);
        if !scope.matches_query(&song, recording) {
            continue;
        }

        let played_at = recording.created_unix_ms / 1000;
        let percentage = percentage_bp(recording.points, recording.max_points);
        let entry = overall
            .entry(recording.song_id.clone())
            .or_insert_with(|| OverallAccum {
                title: song.title.clone(),
                artist: song.artist.clone(),
                best_points: 0,
                best_max_points: 0,
                best_percentage_bp: 0,
                best_at: 0,
                best_profile: String::new(),
                plays: 0,
                last_played: 0,
            });
        entry.plays += 1;
        entry.last_played = entry.last_played.max(played_at);
        let better = entry.best_profile.is_empty()
            || percentage > entry.best_percentage_bp
            || (percentage == entry.best_percentage_bp && recording.points > entry.best_points)
            || (percentage == entry.best_percentage_bp
                && recording.points == entry.best_points
                && played_at > entry.best_at);
        if better {
            entry.best_points = recording.points;
            entry.best_max_points = recording.max_points;
            entry.best_percentage_bp = percentage;
            entry.best_at = played_at;
            entry.best_profile = recording.profile.clone();
        }

        if filter.selected_song.as_deref() == Some(recording.song_id.as_str()) {
            let entry = song_accum.entry(recording.profile.clone()).or_default();
            apply_song_take(entry, recording.points, recording.max_points, played_at);
        }

        history.push(LeaderboardHistoryRow {
            recording_id: recording.id.clone(),
            played_at,
            profile: recording.profile.clone(),
            song_id: recording.song_id.clone(),
            title: song.title.clone(),
            artist: song.artist.clone(),
            points: recording.points,
            max_points: recording.max_points,
            percentage_bp: percentage,
            scoring_version: recording.scoring_version,
        });
    }

    let mut overall_rows: Vec<LeaderboardOverallRow> = overall
        .into_iter()
        .map(|(song_id, entry)| LeaderboardOverallRow {
            rank: 0,
            song_id,
            title: entry.title,
            artist: entry.artist,
            best_points: entry.best_points,
            best_max_points: entry.best_max_points,
            best_percentage_bp: entry.best_percentage_bp,
            plays: entry.plays,
            best_profile: entry.best_profile,
            last_played: entry.last_played,
        })
        .collect();
    overall_rows.sort_by(|left, right| {
        right
            .best_percentage_bp
            .cmp(&left.best_percentage_bp)
            .then_with(|| right.best_points.cmp(&left.best_points))
            .then_with(|| right.plays.cmp(&left.plays))
            .then_with(|| left.title.cmp(&right.title))
    });
    for (index, row) in overall_rows.iter_mut().enumerate() {
        row.rank = index + 1;
    }

    let rows = rank_song_rows(song_accum);

    history.sort_by(|left, right| {
        right
            .played_at
            .cmp(&left.played_at)
            .then_with(|| right.points.cmp(&left.points))
            .then_with(|| left.profile.cmp(&right.profile))
    });

    LeaderboardView {
        overall: overall_rows,
        song: rows,
        history,
    }
}

/// Saved takes of one song that pass the caller's filters, newest first.
///
/// `profile` narrows to a single singer when set. `range` is resolved against
/// `now_unix_secs` with the same inclusive cutoff as [`build`], and `query` is
/// matched case-insensitively against title, artist, album and profile. The
/// `songs` list supplies metadata; takes of songs missing from it fall back to
/// the recording's own title and artist.
pub fn recordings_for_song(
    recordings: &[RecordingView],
    songs: &[SongView],
    song_id: &str,
    profile: Option<&str>,
    range: LeaderboardRange,
    query: &str,
    now_unix_secs: u64,
) -> Vec<RecordingView> {
    let catalog = SongCatalog::new(songs);
    let query = query.to_lowercase();
    let scope = RecordingScope::new(profile, range.cutoff(now_unix_secs), &query);

    let mut matched: Vec<RecordingView> = recordings
        .iter()
        .filter(|recording| recording.song_id == song_id && recording.max_points > 0)
        .filter(|recording| scope.keeps(recording))
        .filter(|recording| {
            scope.query.is_empty() || scope.matches_query(&catalog.resolve(recording), recording)
        })
        .cloned()
        .collect();
    matched.sort_by(|left, right| right.created_unix_ms.cmp(&left.created_unix_ms));
    matched
}

/// Best scored take `profile` ever saved for `song_id`, as `(points, max)`.
/// Other profiles' takes are ignored. `None` when that singer has no scored
/// take of the song.
pub fn best_take_for_song(
    recordings: &[RecordingView],
    song_id: &str,
    profile: &str,
) -> Option<(u32, u32)> {
    recordings
        .iter()
        .filter(|recording| {
            recording.song_id == song_id && recording.profile == profile && recording.max_points > 0
        })
        .max_by(|left, right| {
            let left_percentage = percentage_bp(left.points, left.max_points);
            let right_percentage = percentage_bp(right.points, right.max_points);
            left.points
                .cmp(&right.points)
                .then_with(|| left_percentage.cmp(&right_percentage))
                .then_with(|| left.created_unix_ms.cmp(&right.created_unix_ms))
        })
        .map(|recording| (recording.points, recording.max_points))
}

/// Folds every scored take into its per-song, per-profile aggregate in one
/// pass. `only_song` narrows the pass when the caller needs a single board.
fn accumulate_song_takes<'a>(
    recordings: &'a [RecordingView],
    only_song: Option<&str>,
) -> HashMap<&'a str, HashMap<String, SongAccum>> {
    let mut accumulated: HashMap<&'a str, HashMap<String, SongAccum>> = HashMap::new();
    for recording in recordings {
        if recording.max_points == 0 {
            continue;
        }
        if only_song.is_some_and(|song_id| recording.song_id.as_str() != song_id) {
            continue;
        }
        let entry = accumulated
            .entry(recording.song_id.as_str())
            .or_default()
            .entry(recording.profile.clone())
            .or_default();
        apply_song_take(
            entry,
            recording.points,
            recording.max_points,
            recording.created_unix_ms / 1000,
        );
    }
    accumulated
}

/// Best take per profile for every song that has scored takes, keyed by song
/// id. Built in one pass so a caller can cache the result at data-change time
/// and render borrowed rows instead of re-running the query per frame.
pub fn top_takes_by_song(recordings: &[RecordingView]) -> HashMap<String, Vec<LeaderboardSongRow>> {
    accumulate_song_takes(recordings, None)
        .into_iter()
        .map(|(song_id, accumulated)| (song_id.to_string(), rank_song_rows(accumulated)))
        .collect()
}

/// Best take per profile on `song_id`, highest first and truncated to `limit`
/// rows. Ties break by most recent take, then profile name, so the order is
/// stable. Ranks are 1-based within the returned slice.
pub fn top_takes_for_song(
    recordings: &[RecordingView],
    song_id: &str,
    limit: usize,
) -> Vec<LeaderboardSongRow> {
    let mut accumulated = accumulate_song_takes(recordings, Some(song_id));
    let mut rows = accumulated
        .remove(song_id)
        .map(rank_song_rows)
        .unwrap_or_default();
    rows.truncate(limit);
    rows
}

fn unknown_song_title(song_id: &str) -> String {
    let short: String = song_id.chars().take(8).collect();
    if short.is_empty() {
        "未知歌曲".to_string()
    } else {
        format!("未知歌曲 {short}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecordingView, SongStatus, SongView};

    fn song(id: &str, title: &str, artist: &str) -> SongView {
        SongView {
            id: id.to_string(),
            path: String::new(),
            title: title.to_string(),
            artist: artist.to_string(),
            album: String::new(),
            album_art: None,
            duration_ms: 0,
            status: SongStatus::Ready,
            analysis_percent: None,
            analysis_error: None,
        }
    }

    fn song_full(id: &str, title: &str, artist: &str, album: &str) -> SongView {
        SongView {
            album: album.to_string(),
            ..song(id, title, artist)
        }
    }

    fn recording(profile: &str, song_id: &str, points: u32, played_at_secs: u64) -> RecordingView {
        RecordingView {
            id: format!("{song_id}-{profile}-{played_at_secs}-{points}"),
            song_id: song_id.to_string(),
            profile: profile.to_string(),
            title: String::new(),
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

    fn fixture() -> (Vec<SongView>, Vec<RecordingView>) {
        (
            vec![
                song("s1", "Song A", "Artist A"),
                song("s2", "Song B", "Artist B"),
            ],
            vec![
                recording("alice", "s1", 800, 100),
                recording("bob", "s1", 900, 200),
                recording("alice", "s1", 950, 300),
                recording("alice", "s2", 700, 400),
            ],
        )
    }

    fn filter() -> LeaderboardFilter {
        LeaderboardFilter::default()
    }

    #[test]
    fn overall_aggregates_best_and_plays() {
        let (songs, recordings) = fixture();
        let view = build(&recordings, &songs, &filter());

        assert_eq!(view.history.len(), 4);
        assert_eq!(view.overall.len(), 2);
        assert_eq!(view.overall[0].song_id, "s1");
        assert_eq!(view.overall[0].best_points, 950);
        assert_eq!(view.overall[0].best_profile, "alice");
        assert_eq!(view.overall[0].plays, 3);
        assert_eq!(view.overall[0].rank, 1);
        assert_eq!(view.overall[1].song_id, "s2");
        assert_eq!(view.overall[1].best_points, 700);
        assert_eq!(view.overall[1].rank, 2);
    }

    #[test]
    fn filters_by_profile_range_and_query() {
        let (songs, recordings) = fixture();

        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                profile: Some("bob".to_string()),
                ..filter()
            },
        );
        assert_eq!(view.history.len(), 1);
        assert_eq!(view.overall.len(), 1);
        assert_eq!(view.overall[0].best_points, 900);

        // 7-day range resolved against a `now` whose cutoff is 250, matching
        // the old direct-cutoff call: only takes at 300 and 400 remain.
        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                range: LeaderboardRange::Days7,
                now_unix_secs: 250 + 7 * 86_400,
                ..filter()
            },
        );
        assert_eq!(view.history.len(), 2);
        assert_eq!(view.overall.len(), 2);
        assert_eq!(view.overall[0].best_points, 950);

        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                query: "song b".to_string(),
                ..filter()
            },
        );
        assert_eq!(view.history.len(), 1);
        assert_eq!(view.overall.len(), 1);
        assert_eq!(view.overall[0].song_id, "s2");

        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                query: "bob".to_string(),
                ..filter()
            },
        );
        assert_eq!(view.history.len(), 1);
        assert_eq!(view.history[0].profile, "bob");
    }

    #[test]
    fn song_rows_rank_profiles_for_the_selected_song() {
        let (songs, recordings) = fixture();
        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                selected_song: Some("s1".to_string()),
                ..filter()
            },
        );
        let rows = &view.song;

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].profile, "alice");
        assert_eq!(rows[0].points, 950);
        assert_eq!(rows[0].plays, 2);
        assert_eq!(rows[0].rank, 1);
        assert_eq!(rows[1].profile, "bob");
        assert_eq!(rows[1].points, 900);
        assert_eq!(rows[1].rank, 2);
    }

    #[test]
    fn history_is_newest_first() {
        let (songs, recordings) = fixture();
        let view = build(&recordings, &songs, &filter());

        assert_eq!(view.history[0].played_at, 400);
        assert_eq!(view.history[1].played_at, 300);
        assert_eq!(view.history[2].played_at, 200);
        assert_eq!(view.history[3].played_at, 100);
    }

    #[test]
    fn unknown_songs_get_a_readable_fallback_title() {
        let songs = Vec::new();
        let recordings = vec![recording("alice", "abcdef1234567890", 500, 1)];
        let view = build(&recordings, &songs, &filter());

        assert_eq!(view.history[0].title, "未知歌曲 abcdef12");
        assert_eq!(view.overall[0].title, "未知歌曲 abcdef12");
    }

    #[test]
    fn range_cutoff_boundaries_are_inclusive() {
        let now = 10_000_000;
        assert_eq!(LeaderboardRange::All.cutoff(now), 0);
        assert_eq!(LeaderboardRange::Days7.cutoff(now), now - 7 * 86_400);
        assert_eq!(LeaderboardRange::Days30.cutoff(now), now - 30 * 86_400);

        let songs = vec![song("s1", "Song A", "Artist A")];
        let recordings = vec![
            // Exactly on the 7-day cutoff: kept.
            recording("alice", "s1", 800, now - 7 * 86_400),
            // One second older: dropped.
            recording("bob", "s1", 900, now - 7 * 86_400 - 1),
            // Exactly on the 30-day cutoff: kept by 30 days, dropped by 7.
            recording("carol", "s1", 700, now - 30 * 86_400),
        ];

        let seven = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                range: LeaderboardRange::Days7,
                now_unix_secs: now,
                ..filter()
            },
        );
        assert_eq!(seven.history.len(), 1);
        assert_eq!(seven.history[0].profile, "alice");

        let thirty = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                range: LeaderboardRange::Days30,
                now_unix_secs: now,
                ..filter()
            },
        );
        assert_eq!(thirty.history.len(), 3);
        assert_eq!(thirty.history[0].profile, "alice");
        assert_eq!(thirty.history[1].profile, "bob");
        assert_eq!(thirty.history[2].profile, "carol");
    }

    #[test]
    fn empty_inputs_produce_empty_rows() {
        let view = build(
            &[],
            &[],
            &LeaderboardFilter {
                selected_song: Some("missing".to_string()),
                ..filter()
            },
        );

        assert!(view.overall.is_empty());
        assert!(view.song.is_empty());
        assert!(view.history.is_empty());
    }

    #[test]
    fn recordings_for_song_filters_by_profile_and_is_newest_first() {
        let (songs, recordings) = fixture();

        let all = recordings_for_song(
            &recordings,
            &songs,
            "s1",
            None,
            LeaderboardRange::All,
            "",
            0,
        );
        assert_eq!(all.len(), 3);
        assert_eq!(
            all.iter()
                .map(|recording| recording.created_unix_ms / 1000)
                .collect::<Vec<_>>(),
            vec![300, 200, 100]
        );

        let alice = recordings_for_song(
            &recordings,
            &songs,
            "s1",
            Some("alice"),
            LeaderboardRange::All,
            "",
            0,
        );
        assert_eq!(alice.len(), 2);
        assert!(alice.iter().all(|recording| recording.profile == "alice"));
        assert_eq!(alice[0].points, 950);
    }

    #[test]
    fn recordings_for_song_respects_range_boundaries_inclusively() {
        let now = 10_000_000;
        let songs = vec![song("s1", "Song A", "Artist A")];
        let recordings = vec![
            // Exactly on the 7-day cutoff: kept.
            recording("alice", "s1", 800, now - 7 * 86_400),
            // One second older than the 7-day cutoff: dropped.
            recording("bob", "s1", 900, now - 7 * 86_400 - 1),
            // Exactly on the 30-day cutoff: kept by 30 days only.
            recording("carol", "s1", 700, now - 30 * 86_400),
            // One second older than the 30-day cutoff: always dropped.
            recording("dave", "s1", 600, now - 30 * 86_400 - 1),
        ];

        let seven = recordings_for_song(
            &recordings,
            &songs,
            "s1",
            None,
            LeaderboardRange::Days7,
            "",
            now,
        );
        assert_eq!(seven.len(), 1);
        assert_eq!(seven[0].profile, "alice");

        let thirty = recordings_for_song(
            &recordings,
            &songs,
            "s1",
            None,
            LeaderboardRange::Days30,
            "",
            now,
        );
        assert_eq!(thirty.len(), 3);
        assert_eq!(
            thirty
                .iter()
                .map(|recording| recording.profile.as_str())
                .collect::<Vec<_>>(),
            vec!["alice", "bob", "carol"]
        );
    }

    #[test]
    fn recordings_for_song_query_matches_title_artist_album_and_profile() {
        let songs = vec![
            song_full("s1", "Nightingale", "Adele", "25"),
            song("s2", "Other", "Someone"),
        ];
        let recordings = vec![
            recording("alice", "s1", 800, 100),
            recording("bob", "s2", 700, 200),
        ];
        let matches = |query: &str| {
            recordings_for_song(
                &recordings,
                &songs,
                "s1",
                None,
                LeaderboardRange::All,
                query,
                0,
            )
            .len()
        };

        assert_eq!(matches("night"), 1);
        assert_eq!(matches("adele"), 1);
        assert_eq!(matches("25"), 1);
        assert_eq!(matches("ALICE"), 1);
        assert_eq!(matches("missing"), 0);
    }

    #[test]
    fn query_matches_across_space_joined_fields() {
        let songs = vec![song_full("s1", "Nightingale", "Adele", "25")];
        let recordings = vec![recording("alice", "s1", 800, 100)];
        let matches = |query: &str| {
            build(
                &recordings,
                &songs,
                &LeaderboardFilter {
                    query: query.to_string(),
                    ..filter()
                },
            )
            .history
            .len()
        };

        // Spans title/artist, artist/album and album/profile boundaries.
        assert_eq!(matches("nightingale adele"), 1);
        assert_eq!(matches("adele 25"), 1);
        assert_eq!(matches("25 alice"), 1);
        assert_eq!(matches("nightingale adele 25 alice"), 1);
        // The joined text keeps field order.
        assert_eq!(matches("adele nightingale"), 0);
    }

    #[test]
    fn unknown_song_query_uses_each_recordings_own_fallback_text() {
        let songs = Vec::new();
        let mut first = recording("alice", "unknown-1", 800, 100);
        first.title = "Hidden Track".to_string();
        first.artist = "Nobody".to_string();
        let mut second = recording("bob", "unknown-1", 700, 200);
        second.title = "Other Tune".to_string();
        second.artist = "Somebody".to_string();
        let recordings = vec![first, second];

        let matches = |query: &str| {
            build(
                &recordings,
                &songs,
                &LeaderboardFilter {
                    query: query.to_string(),
                    ..filter()
                },
            )
            .history
            .len()
        };

        // A shared unknown song id must not memoize one take's title/artist.
        assert_eq!(matches("hidden"), 1);
        assert_eq!(matches("other tune"), 1);
        assert_eq!(matches("hidden track nobody"), 1);
        assert_eq!(matches("somebody"), 1);

        let view = build(&recordings, &songs, &filter());
        let titles: Vec<&str> = view.history.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, vec!["Other Tune", "Hidden Track"]);
    }

    #[test]
    fn empty_query_keeps_every_recording() {
        let (songs, recordings) = fixture();
        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                query: String::new(),
                ..filter()
            },
        );

        assert_eq!(view.history.len(), recordings.len());
        assert_eq!(view.overall.len(), 2);
    }

    #[test]
    fn focused_queries_return_empty_on_no_match() {
        let (songs, recordings) = fixture();

        assert!(
            recordings_for_song(
                &recordings,
                &songs,
                "missing",
                None,
                LeaderboardRange::All,
                "",
                0
            )
            .is_empty()
        );
        assert!(
            recordings_for_song(
                &recordings,
                &songs,
                "s1",
                Some("nobody"),
                LeaderboardRange::All,
                "",
                0
            )
            .is_empty()
        );
        assert!(recordings_for_song(&[], &[], "s1", None, LeaderboardRange::All, "", 0).is_empty());

        assert_eq!(best_take_for_song(&recordings, "missing", "alice"), None);
        assert_eq!(best_take_for_song(&recordings, "s1", "nobody"), None);
        assert!(top_takes_for_song(&recordings, "missing", 10).is_empty());
    }

    #[test]
    fn best_take_only_uses_the_requested_profile() {
        let (_, recordings) = fixture();

        assert_eq!(
            best_take_for_song(&recordings, "s1", "alice"),
            Some((950, 1_000))
        );
        assert_eq!(
            best_take_for_song(&recordings, "s1", "bob"),
            Some((900, 1_000))
        );
        assert_eq!(best_take_for_song(&recordings, "s1", "carol"), None);
        assert_eq!(
            best_take_for_song(&recordings, "s2", "alice"),
            Some((700, 1_000))
        );
        assert_eq!(best_take_for_song(&recordings, "s2", "bob"), None);
    }

    #[test]
    fn top_scores_dedupes_profiles_and_breaks_ties_stably() {
        let recordings = vec![
            recording("alice", "s1", 800, 100),
            recording("alice", "s1", 900, 110),
            recording("bob", "s1", 900, 200),
            recording("carol", "s1", 900, 200),
            recording("dave", "s1", 850, 300),
        ];

        let rows = top_takes_for_song(&recordings, "s1", 10);
        let summary: Vec<(&str, u32)> = rows
            .iter()
            .map(|row| (row.profile.as_str(), row.points))
            .collect();
        assert_eq!(
            summary,
            vec![("bob", 900), ("carol", 900), ("alice", 900), ("dave", 850),]
        );
        assert_eq!(
            rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );

        let alice = rows
            .iter()
            .find(|row| row.profile == "alice")
            .expect("alice row");
        assert_eq!(alice.points, 900);
        assert_eq!(alice.plays, 2);
        assert_eq!(alice.last_played, 110);
    }

    #[test]
    fn top_scores_truncates_to_limit() {
        let recordings = vec![
            recording("alice", "s1", 900, 10),
            recording("bob", "s1", 800, 20),
            recording("carol", "s1", 700, 30),
        ];

        let rows = top_takes_for_song(&recordings, "s1", 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].profile, "alice");
        assert_eq!(rows[1].profile, "bob");
        assert!(top_takes_for_song(&recordings, "s1", 0).is_empty());
    }

    #[test]
    fn build_song_rows_match_the_focused_top_scores() {
        let (songs, recordings) = fixture();
        let view = build(
            &recordings,
            &songs,
            &LeaderboardFilter {
                selected_song: Some("s1".to_string()),
                ..filter()
            },
        );

        assert_eq!(view.song, top_takes_for_song(&recordings, "s1", usize::MAX));
    }

    #[test]
    fn grouped_top_rows_match_the_single_song_query() {
        let (_, recordings) = fixture();
        let grouped = top_takes_by_song(&recordings);

        assert_eq!(grouped.len(), 2);
        assert_eq!(
            grouped.get("s1"),
            Some(&top_takes_for_song(&recordings, "s1", usize::MAX))
        );
        assert_eq!(
            grouped.get("s2"),
            Some(&top_takes_for_song(&recordings, "s2", usize::MAX))
        );
        assert!(!grouped.contains_key("missing"));
    }

    #[test]
    fn grouped_top_rows_skip_unscored_takes() {
        let mut unscored = recording("alice", "s1", 500, 1);
        unscored.max_points = 0;

        assert!(top_takes_by_song(&[unscored]).is_empty());
    }
}
