//! Cross-screen render helpers: shared rows, headers, covers and formatters.
//!
//! These helpers are stateless and must not depend on a particular screen
//! module, so screens can be split without depending on each other.

use super::super::*;

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, MouseButton, MouseDownEvent, ObjectFit, SharedString, div, img, px, rgb,
    rgba,
};
use kba_core::scoring::{grade_for_percentage_bp, percentage_bp};
use kba_core::{LyricSegment, SongStatus, SongView};
use kba_ui::theme::Theme;

/// The shared outer shell for blocking modals: a full-window dimmed backdrop
/// that centers the screen-owned panel. Only this backdrop is common; each
/// screen keeps its panel width, title, copy and buttons.
pub(crate) fn modal_scrim(panel: AnyElement) -> AnyElement {
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x000000c4))
        .occlude()
        .child(panel)
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SongRowMode {
    Library,
    SingPicker,
}

/// Uniform list items must all measure the same height. The 2px gap that used
/// to come from `flex_col().gap()` now lives inside each wrapper.
pub(crate) fn library_row_frame(row: AnyElement) -> AnyElement {
    div().h(px(62.0)).pb(px(2.0)).child(row).into_any_element()
}

pub(crate) fn song_table_header(theme: Theme) -> AnyElement {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(10.0))
        .px(px(32.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(rgb(theme.border))
        .text_xs()
        .text_color(rgb(theme.muted))
        .child(div().w(px(30.0)).text_left().child("#"))
        .child(div().w(px(44.0)))
        .child(div().flex_1().child("歌曲"))
        .child(div().w(px(110.0)).child("歌手"))
        .child(div().w(px(140.0)).child("专辑"))
        .child(div().w(px(56.0)).text_right().child("时长"))
        .child(div().w(px(76.0)).text_right().child("状态"))
        .into_any_element()
}

pub(crate) fn library_song_row(
    theme: Theme,
    song: &SongView,
    number: usize,
    selected: bool,
    playing: bool,
    mode: SongRowMode,
    cx: &Context<RootView>,
) -> AnyElement {
    let id_click = song.id.clone();
    let id_menu = song.id.clone();
    let status_color = if playing {
        theme.accent
    } else {
        match song.status {
            SongStatus::Ready => theme.success,
            SongStatus::Failed => theme.danger,
            SongStatus::Analyzing => theme.accent,
            SongStatus::Queued | SongStatus::Unanalyzed => theme.muted,
        }
    };
    let status_text = if playing {
        "播放中".to_string()
    } else {
        status_label(song)
    };

    div()
        .id(SharedString::from(format!("library-song-{}", song.id)))
        .flex()
        .items_center()
        .gap(px(10.0))
        .h(px(60.0))
        .px(px(16.0))
        .rounded(px(6.0))
        .bg(rgb(if selected {
            theme.surface_raised
        } else {
            theme.background
        }))
        .border_1()
        .border_color(rgb(if selected {
            theme.accent
        } else {
            theme.background
        }))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(
                move |view, event: &MouseDownEvent, _window, cx| match mode {
                    SongRowMode::Library => {
                        view.select_song(id_click.clone(), cx);
                        if event.click_count >= 2 {
                            view.play_song(id_click.clone(), cx);
                        }
                    }
                    SongRowMode::SingPicker => {
                        view.select_song(id_click.clone(), cx);
                        if event.click_count >= 2 {
                            view.close_overlay(OverlayId::SongMenu);
                            view.enter_song(id_click.clone(), cx);
                        }
                    }
                },
            ),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, _window, cx| {
                view.open_song_menu(
                    id_menu.clone(),
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    cx,
                );
            }),
        )
        .child(
            div()
                .w(px(30.0))
                .flex_shrink_0()
                .text_left()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(number.to_string()),
        )
        .child(div().w(px(44.0)).child(library_cover(theme, song)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .truncate()
                .child(song.title.clone()),
        )
        .child(
            div()
                .w(px(110.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .truncate()
                .child(display_artist(song)),
        )
        .child(
            div()
                .w(px(140.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .truncate()
                .child(display_album(song)),
        )
        .child(
            div()
                .w(px(56.0))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(format_duration(song.duration_ms)),
        )
        .child(
            div()
                .w(px(76.0))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(status_color))
                .truncate()
                .child(status_text),
        )
        .into_any_element()
}

fn library_cover(theme: Theme, song: &SongView) -> AnyElement {
    let Some(path) = song.album_art.as_deref().filter(|path| !path.is_empty()) else {
        return library_cover_placeholder(theme);
    };

    div()
        .w_full()
        .h(px(44.0))
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(rgb(theme.surface_raised))
        .child(
            img(PathBuf::from(path))
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || library_cover_placeholder(theme)),
        )
        .into_any_element()
}

fn library_cover_placeholder(theme: Theme) -> AnyElement {
    div()
        .w_full()
        .h(px(44.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(theme.surface_raised))
        .text_lg()
        .text_color(rgb(theme.muted))
        .child("♪")
        .into_any_element()
}

fn status_label(song: &SongView) -> String {
    match song.status {
        SongStatus::Unanalyzed => "未分析".to_string(),
        SongStatus::Queued => "排队中".to_string(),
        SongStatus::Analyzing => match song.analysis_percent {
            Some(percent) => format!("分析中 {percent}%"),
            None => "分析中".to_string(),
        },
        SongStatus::Ready => "可唱".to_string(),
        SongStatus::Failed => "失败".to_string(),
    }
}

pub(crate) fn sing_header_button(
    id: &'static str,
    theme: Theme,
    label: &'static str,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    ui::header_button(
        id,
        theme,
        label,
        cx.listener(move |view, _event, _window, cx| handler(view, cx)),
    )
}

/// Only call out a lyric gap when it is long enough to feel like an interlude.
const LYRIC_GAP_THRESHOLD_MS: u32 = 3_500;

/// Caption for a long instrumental gap between two lyric lines. Intro and
/// outro gaps are handled by the skip buttons instead.
pub(crate) fn lyric_gap_caption(lyrics: &[LyricSegment], position_ms: u32) -> Option<String> {
    let next_index = lyrics
        .iter()
        .position(|segment| segment.start_ms > position_ms)?;
    if next_index == 0 {
        return None;
    }

    let previous = &lyrics[next_index - 1];
    if position_ms < previous.end_ms {
        return None;
    }

    let next = &lyrics[next_index];
    let gap_ms = next.start_ms.saturating_sub(previous.end_ms);
    if gap_ms < LYRIC_GAP_THRESHOLD_MS {
        return None;
    }

    let until_ms = next.start_ms.saturating_sub(position_ms);
    if until_ms == 0 {
        return None;
    }
    Some(format!("下句歌词 {} 秒后开始", until_ms.div_ceil(1_000)))
}

pub(crate) fn active_lyric_index(lyrics: &[LyricSegment], position_ms: u32) -> Option<usize> {
    lyrics
        .iter()
        .position(|segment| segment.is_active(position_ms))
        .or_else(|| {
            lyrics
                .iter()
                .rposition(|segment| segment.start_ms <= position_ms)
        })
}

pub(crate) fn format_date(unix_ms: u64) -> String {
    let seconds = unix_ms / 1000;
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub(crate) fn grade_text(percentage_bp: u16) -> &'static str {
    grade_for_percentage_bp(percentage_bp).label()
}

pub(crate) fn score_points(points: u32, max_points: u32) -> String {
    if max_points == 0 {
        "未评分".to_string()
    } else {
        points.to_string()
    }
}

pub(crate) fn score_detail(points: u32, max_points: u32) -> String {
    score_short(points, max_points)
}

pub(crate) fn score_short(points: u32, max_points: u32) -> String {
    if max_points == 0 {
        return "未评分".to_string();
    }
    let percentage = percentage_bp(points, max_points);
    format!("{} · {}", grade_text(percentage), points)
}

pub(crate) fn format_duration(duration_ms: u64) -> String {
    let total_seconds = duration_ms / 1000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes}:{seconds:02}")
}

pub(crate) fn display_artist(song: &SongView) -> String {
    if song.artist.is_empty() || song.artist.eq_ignore_ascii_case("unknown artist") {
        "未知歌手".to_string()
    } else {
        song.artist.clone()
    }
}

pub(crate) fn display_album(song: &SongView) -> String {
    if song.album.is_empty() || song.album.eq_ignore_ascii_case("unknown album") {
        "未知专辑".to_string()
    } else {
        song.album.clone()
    }
}

pub(crate) fn unknown_song_title(song_id: &str) -> String {
    let short: String = song_id.chars().take(8).collect();
    if short.is_empty() {
        "未知歌曲".to_string()
    } else {
        format!("未知歌曲 {short}")
    }
}
