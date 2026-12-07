//! Screen modules: one file per screen, each contributing `impl RootView`
//! methods and the free render helpers they use.

pub(crate) mod kit;
pub(crate) mod leaderboard;
pub(crate) mod library;
pub(crate) mod settings;
pub(crate) mod setup;
pub(crate) mod sing;
pub(crate) mod works;

pub(crate) use kit::{
    SongRowMode, active_lyric_index, display_artist, format_date, format_duration, grade_text,
    library_row_frame, library_song_row, lyric_gap_caption, score_detail, score_points,
    score_short, sing_header_button, song_table_header, unknown_song_title,
};
