//! Leaderboard screen: tabs, ranges, rows, recordings and date formatting.

use super::super::*;

use super::{
    display_artist, format_date, format_duration, kit, score_detail, score_short,
    unknown_song_title,
};

use std::ops::Range;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::requests::Resource;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, ScrollHandle, SharedString, div, px, rgb, rgba, uniform_list,
};
use kba_core::leaderboard::{
    LeaderboardHistoryRow, LeaderboardOverallRow, LeaderboardRange, LeaderboardSongRow,
};
use kba_ui::button::{ButtonKind, ButtonSpec};
use kba_ui::theme::Theme;

#[derive(Clone, Debug)]
pub(crate) struct LeaderboardRecordingFilter {
    song_id: String,
}

fn leaderboard_range_label(range: LeaderboardRange) -> &'static str {
    match range {
        LeaderboardRange::All => "全部时间",
        LeaderboardRange::Days7 => "近 7 天",
        LeaderboardRange::Days30 => "近 30 天",
    }
}

fn leaderboard_now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

const LEADERBOARD_ROW_HEIGHT: f32 = 46.0;
const LB_RANK_WIDTH: f32 = 48.0;
const LB_SCORE_WIDTH: f32 = 72.0;
const LB_COUNT_WIDTH: f32 = 72.0;
const LB_PROFILE_WIDTH: f32 = 120.0;
const LB_DATE_WIDTH: f32 = 140.0;
const LB_ARTIST_WIDTH: f32 = 140.0;
const LB_ACTION_WIDTH: f32 = 64.0;
impl RootView {
    fn set_leaderboard_tab(&mut self, tab: LeaderboardTab, cx: &mut Context<Self>) {
        if self.leaderboard_panel.set_tab(tab) {
            cx.notify();
        }
    }

    fn set_leaderboard_profile(&mut self, profile: Option<String>, cx: &mut Context<Self>) {
        let now = leaderboard_now_unix_secs();
        if self.leaderboard_panel.set_profile(
            profile,
            self.recordings_store.all(),
            self.catalog.songs(),
            now,
        ) {
            cx.notify();
        }
    }

    fn set_leaderboard_range(&mut self, range: LeaderboardRange, cx: &mut Context<Self>) {
        let now = leaderboard_now_unix_secs();
        if self.leaderboard_panel.set_range(
            range,
            self.recordings_store.all(),
            self.catalog.songs(),
            now,
        ) {
            cx.notify();
        }
    }

    fn open_leaderboard_recordings(
        &mut self,
        song_id: String,
        profile: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let recordings = self.recordings_store.recordings_for_song(
            self.catalog.songs(),
            &song_id,
            profile.as_deref(),
            self.leaderboard_panel.leaderboard_range,
            self.leaderboard_panel.leaderboard_search.trim(),
            leaderboard_now_unix_secs(),
        );
        let count =
            self.leaderboard_panel
                .show_recordings(song_id.clone(), profile.clone(), recordings);
        if count == 0 {
            self.status_line.info("没有找到关联的录音".to_string());
            cx.notify();
            return;
        }
        // Even a single take goes through the list first: the user can see
        // which recording it is, then press 查看 to jump.
        self.leaderboard_recordings = Some(LeaderboardRecordingFilter { song_id });
        self.open_overlay(OverlayId::LeaderboardRecordings);
        cx.notify();
    }

    fn close_leaderboard_recordings(&mut self, cx: &mut Context<Self>) {
        self.close_overlay(OverlayId::LeaderboardRecordings);
        cx.notify();
    }

    pub(crate) fn open_leaderboard_song(&mut self, song_id: String, cx: &mut Context<Self>) {
        self.leaderboard_panel.open_song(song_id);
        self.rebuild_leaderboard_rows();
        self.leaderboard_panel.reset_scroll();
        self.go_leaderboard(cx);
    }

    fn clear_leaderboard_search(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.leaderboard_panel.leaderboard_search_input.as_ref() {
            cx.update_entity(input, |input, cx| input.clear(cx));
        }
        let now = leaderboard_now_unix_secs();
        self.leaderboard_panel
            .clear_search(self.recordings_store.all(), self.catalog.songs(), now);
        cx.notify();
    }

    fn leaderboard_scroll_handle(&self) -> ScrollHandle {
        self.leaderboard_panel.scroll_handle()
    }

    pub(crate) fn rebuild_leaderboard_rows(&mut self) {
        self.leaderboard_panel
            .reconcile_profile(self.recordings_store.names());
        let now = leaderboard_now_unix_secs();
        self.leaderboard_panel
            .rebuild(self.recordings_store.all(), self.catalog.songs(), now);
    }

    pub(crate) fn render_leaderboard(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let loading =
            self.requests.is_loading(Resource::Recordings) && self.recordings_store.is_empty();
        let plays = self.leaderboard_panel.leaderboard_history.len();
        let songs = self.leaderboard_panel.leaderboard_overall.len();
        let profile_count = self.recordings_store.names().len();
        let show_profiles = profile_count > 1;

        let tabs = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .flex_wrap()
            .child(button(
                theme,
                ButtonSpec::label("lb-tab-overall", ButtonKind::Chip, "歌曲总榜")
                    .active(self.leaderboard_panel.leaderboard_tab == LeaderboardTab::Overall),
                cx,
                |view, cx| view.set_leaderboard_tab(LeaderboardTab::Overall, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label("lb-tab-song", ButtonKind::Chip, "本曲榜")
                    .active(self.leaderboard_panel.leaderboard_tab == LeaderboardTab::Song),
                cx,
                |view, cx| view.set_leaderboard_tab(LeaderboardTab::Song, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label("lb-tab-history", ButtonKind::Chip, "录音历史")
                    .active(self.leaderboard_panel.leaderboard_tab == LeaderboardTab::History),
                cx,
                |view, cx| view.set_leaderboard_tab(LeaderboardTab::History, cx),
            ));

        let mut profile_chips = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_wrap()
            .child(button(
                theme,
                ButtonSpec::label("lb-profile-all", ButtonKind::Chip, "全部演唱者")
                    .active(self.leaderboard_panel.leaderboard_profile.is_none()),
                cx,
                |view, cx| view.set_leaderboard_profile(None, cx),
            ));
        for (index, name) in self.recordings_store.names().iter().enumerate() {
            let selected =
                self.leaderboard_panel.leaderboard_profile.as_deref() == Some(name.as_str());
            let label = if self.recordings_store.active_profile_name() == Some(name.as_str()) {
                format!("{name}（当前）")
            } else {
                name.clone()
            };
            let profile = name.clone();
            profile_chips = profile_chips.child(button(
                theme,
                ButtonSpec::label(format!("lb-profile-{index}"), ButtonKind::Chip, label)
                    .active(selected),
                cx,
                move |view, cx| view.set_leaderboard_profile(Some(profile.clone()), cx),
            ));
        }

        let mut range_chips = div().flex().items_center().gap(px(6.0)).flex_wrap();
        for range in [
            LeaderboardRange::All,
            LeaderboardRange::Days7,
            LeaderboardRange::Days30,
        ] {
            range_chips = range_chips.child(button(
                theme,
                ButtonSpec::label(
                    format!("lb-range-{}", leaderboard_range_label(range)),
                    ButtonKind::Chip,
                    leaderboard_range_label(range),
                )
                .active(self.leaderboard_panel.leaderboard_range == range),
                cx,
                move |view, cx| view.set_leaderboard_range(range, cx),
            ));
        }

        let search = self
            .leaderboard_panel
            .leaderboard_search_input
            .as_ref()
            .map(|input| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .w(px(260.0))
                    .child(div().flex_1().min_w(px(0.0)).child(input.clone()))
                    .when(
                        !self.leaderboard_panel.leaderboard_search.is_empty(),
                        |this| {
                            this.child(button(
                                theme,
                                ButtonSpec::label("lb-clear-search", ButtonKind::Icon, "✕"),
                                cx,
                                |view, cx| view.clear_leaderboard_search(cx),
                            ))
                        },
                    )
                    .into_any_element()
            });

        let selected_song = self
            .leaderboard_panel
            .leaderboard_song
            .as_deref()
            .and_then(|id| self.catalog.song(id));
        let song_title = selected_song
            .map(|song| song.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| {
                self.leaderboard_panel
                    .leaderboard_song
                    .as_deref()
                    .map(unknown_song_title)
            });
        let song_artist = selected_song.map(display_artist).unwrap_or_default();

        let mut body = div().flex().w_full().flex_col().flex_1().min_h(px(0.0));
        let (header, list): (AnyElement, AnyElement) = match self.leaderboard_panel.leaderboard_tab
        {
            LeaderboardTab::Overall => {
                let list = if self.leaderboard_panel.leaderboard_overall.is_empty() {
                    leaderboard_empty(
                        theme,
                        if loading {
                            "正在读取录音…"
                        } else if self.recordings_store.is_empty() {
                            "还没有保存的演唱录音。唱完一首歌并保存录音后，作品会出现在这里。"
                        } else {
                            "没有匹配的歌曲。"
                        },
                    )
                } else {
                    uniform_list(
                        "leaderboard-overall",
                        self.leaderboard_panel.leaderboard_overall.len(),
                        cx.processor(|view: &mut RootView, range: Range<usize>, _window, cx| {
                            range
                                .map(|index| {
                                    leaderboard_overall_row(
                                        view.theme,
                                        &view.leaderboard_panel.leaderboard_overall[index],
                                        view.recordings_store.names().len() > 1,
                                        view.leaderboard_panel.leaderboard_profile.clone(),
                                        cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .track_scroll(self.leaderboard_panel.leaderboard_scroll.clone())
                    .into_any_element()
                };
                (leaderboard_overall_header(theme, show_profiles), list)
            }
            LeaderboardTab::Song => {
                let caption = div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(32.0))
                    .pb(px(6.0))
                    .text_sm()
                    .child(div().text_color(rgb(theme.muted)).child("本曲："))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(song_title.clone().unwrap_or_else(|| "未选择".to_string())),
                    )
                    .when(!song_artist.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.muted))
                                .child(song_artist.clone()),
                        )
                    })
                    .when(self.leaderboard_panel.leaderboard_song.is_none(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.muted))
                                .child("（在歌曲总榜或历史里点一首歌可以切换）"),
                        )
                    });
                body = body.child(caption);
                let list = if self.leaderboard_panel.leaderboard_song.is_none() {
                    leaderboard_empty(theme, "先在歌曲总榜或历史里选择一首歌。")
                } else if self.leaderboard_panel.leaderboard_song_rows.is_empty() {
                    leaderboard_empty(
                        theme,
                        if loading {
                            "正在读取录音…"
                        } else {
                            "这首歌还没有符合筛选的录音。"
                        },
                    )
                } else {
                    uniform_list(
                        "leaderboard-song",
                        self.leaderboard_panel.leaderboard_song_rows.len(),
                        cx.processor(|view: &mut RootView, range: Range<usize>, _window, cx| {
                            range
                                .map(|index| {
                                    let row = &view.leaderboard_panel.leaderboard_song_rows[index];
                                    let active = view.recordings_store.active_profile_name()
                                        == Some(row.profile.as_str());
                                    leaderboard_song_row(
                                        view.theme,
                                        row,
                                        active,
                                        view.recordings_store.names().len() > 1,
                                        view.leaderboard_panel
                                            .leaderboard_song
                                            .clone()
                                            .unwrap_or_default(),
                                        cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .track_scroll(self.leaderboard_panel.leaderboard_scroll.clone())
                    .into_any_element()
                };
                (leaderboard_song_header(theme, show_profiles), list)
            }
            LeaderboardTab::History => {
                let list = if self.leaderboard_panel.leaderboard_history.is_empty() {
                    leaderboard_empty(
                        theme,
                        if loading {
                            "正在读取录音…"
                        } else {
                            "还没有符合筛选的录音。"
                        },
                    )
                } else {
                    uniform_list(
                        "leaderboard-history",
                        self.leaderboard_panel.leaderboard_history.len(),
                        cx.processor(|view: &mut RootView, range: Range<usize>, _window, cx| {
                            range
                                .map(|index| {
                                    leaderboard_history_row(
                                        view.theme,
                                        &view.leaderboard_panel.leaderboard_history[index],
                                        view.recordings_store.names().len() > 1,
                                        cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .track_scroll(self.leaderboard_panel.leaderboard_scroll.clone())
                    .into_any_element()
                };
                (leaderboard_history_header(theme, show_profiles), list)
            }
        };

        let list_area = div()
            .relative()
            .flex()
            .w_full()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .child(list)
            .child(self.render_list_scrollbar(self.leaderboard_scroll_handle(), cx));

        div()
            .flex()
            .flex_col()
            .flex_1()
            .bg(rgb(theme.background))
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(16.0))
                    .px(px(32.0))
                    .pt(px(24.0))
                    .pb(px(14.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .child("排行榜"),
                            )
                            .child(div().text_sm().text_color(rgb(theme.muted)).child(
                                if show_profiles {
                                    format!(
                                        "{plays} 条录音 · {songs} 首歌 · {profile_count} 位演唱者"
                                    )
                                } else {
                                    format!("{plays} 条录音 · {songs} 首歌")
                                },
                            )),
                    )
                    .child(button(
                        theme,
                        ButtonSpec::label(
                            "lb-refresh",
                            ButtonKind::Action,
                            if self.requests.is_loading(Resource::Recordings) {
                                "刷新中…"
                            } else {
                                "刷新"
                            },
                        )
                        .enabled(!self.requests.is_loading(Resource::Recordings)),
                        cx,
                        |view, cx| {
                            view.request_profiles();
                            view.request_recordings();
                            cx.notify();
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .px(px(32.0))
                    .pb(px(14.0))
                    .child(tabs)
                    .when(show_profiles, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .flex_wrap()
                                .child(
                                    div()
                                        .w(px(40.0))
                                        .text_xs()
                                        .text_color(rgb(theme.muted))
                                        .child("演唱者"),
                                )
                                .child(profile_chips),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .flex_wrap()
                            .child(
                                div()
                                    .w(px(40.0))
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .child("时间"),
                            )
                            .child(range_chips)
                            .child(div().flex_1())
                            .when_some(search, |this, search| this.child(search)),
                    ),
            )
            .child(body.child(header).child(list_area))
            .into_any_element()
    }

    pub(crate) fn render_leaderboard_recordings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(filter) = self.leaderboard_recordings.as_ref() else {
            return div().into_any_element();
        };
        let recordings = self.leaderboard_panel.recordings_overlay();
        let show_profiles = self.recordings_store.names().len() > 1;
        let song = self.catalog.song(&filter.song_id);
        let title = song
            .map(|song| song.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| {
                recordings
                    .first()
                    .map(|recording| recording.title.clone())
                    .filter(|title| !title.is_empty())
            })
            .unwrap_or_else(|| unknown_song_title(&filter.song_id));
        let artist = song
            .map(display_artist)
            .or_else(|| recordings.first().map(|recording| recording.artist.clone()))
            .unwrap_or_default();
        let count = recordings.len();

        let rows = recordings.iter().map(|recording| {
            let view_recording = Arc::clone(recording);
            let mut detail = format!(
                "{} · {}",
                score_detail(recording.points, recording.max_points),
                format_duration(recording.duration_ms)
            );
            if show_profiles {
                detail.push_str(&format!(" · {}", recording.profile));
            }
            div()
                .id(SharedString::from(format!(
                    "lb-recordings-{}",
                    recording.id
                )))
                .flex()
                .items_center()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(8.0))
                .bg(rgb(theme.surface))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_sm()
                                .truncate()
                                .child(format_date(recording.created_unix_ms)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.muted))
                                .truncate()
                                .child(detail),
                        ),
                )
                .child(button(
                    theme,
                    ButtonSpec::label(
                        format!("lb-recordings-open-{}", recording.id),
                        ButtonKind::Action,
                        "查看",
                    ),
                    cx,
                    move |view, cx| view.open_works_recording((*view_recording).clone(), cx),
                ))
                .into_any_element()
        });

        kit::modal_scrim(
            div()
                .occlude()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .w(px(620.0))
                .max_w(px(720.0))
                .max_h(px(620.0))
                .p(px(22.0))
                .rounded(px(16.0))
                .bg(rgb(theme.surface))
                .border_1()
                .border_color(rgb(theme.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_weight(FontWeight::BOLD)
                                        .truncate()
                                        .child("相关录音"),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(theme.muted))
                                        .truncate()
                                        .child(if artist.is_empty() {
                                            format!("{title} · {count} 条录音")
                                        } else {
                                            format!("{title} · {artist} · {count} 条录音")
                                        }),
                                ),
                        )
                        .child(button(
                            theme,
                            ButtonSpec::label("lb-recordings-close", ButtonKind::Action, "关闭"),
                            cx,
                            |view, cx| view.close_leaderboard_recordings(cx),
                        )),
                )
                .child(
                    div()
                        .id("lb-recordings-list")
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .max_h(px(430.0))
                        .overflow_y_scroll()
                        .when(count == 0, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .py(px(28.0))
                                    .text_sm()
                                    .text_color(rgb(theme.muted))
                                    .child("没有找到关联的录音文件。"),
                            )
                        })
                        .children(rows),
                )
                .into_any_element(),
        )
    }
}
fn leaderboard_empty(theme: Theme, message: &str) -> AnyElement {
    div()
        .flex()
        .w_full()
        .flex_col()
        .items_center()
        .justify_center()
        .flex_1()
        .px(px(32.0))
        .child(
            div()
                .text_lg()
                .text_color(rgb(theme.muted))
                .child(message.to_string()),
        )
        .into_any_element()
}

fn leaderboard_work_button(
    id: impl Into<SharedString>,
    theme: Theme,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_end()
        .w(px(LB_ACTION_WIDTH))
        .flex_shrink_0()
        .child(button(
            theme,
            ButtonSpec::label(id, ButtonKind::Compact, "查看"),
            cx,
            handler,
        ))
        .occlude()
        .into_any_element()
}

fn leaderboard_rank(theme: Theme, rank: usize) -> AnyElement {
    div()
        .w(px(LB_RANK_WIDTH))
        .flex_shrink_0()
        .text_sm()
        .text_color(rgb(if rank <= 3 { theme.accent } else { theme.muted }))
        .when(rank <= 3, |this| this.font_weight(FontWeight::BOLD))
        .child(format!("#{rank}"))
        .into_any_element()
}

fn leaderboard_overall_header(theme: Theme, show_profiles: bool) -> AnyElement {
    div()
        .flex()
        .w_full()
        .items_center()
        .h(px(30.0))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgb(theme.border))
        .text_xs()
        .text_color(rgb(theme.muted))
        .child(div().w(px(LB_RANK_WIDTH)).child("排名"))
        .child(div().flex_1().min_w(px(0.0)).child("歌曲"))
        .child(div().w(px(LB_ARTIST_WIDTH)).flex_shrink_0().child("歌手"))
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("最佳"),
        )
        .child(
            div()
                .w(px(LB_COUNT_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("录音数"),
        )
        .when(show_profiles, |this| {
            this.child(
                div()
                    .w(px(LB_PROFILE_WIDTH))
                    .flex_shrink_0()
                    .child("最佳演唱者"),
            )
        })
        .child(
            div()
                .w(px(LB_DATE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("最近"),
        )
        .child(
            div()
                .w(px(LB_ACTION_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("操作"),
        )
        .into_any_element()
}

fn leaderboard_overall_row(
    theme: Theme,
    row: &LeaderboardOverallRow,
    show_profiles: bool,
    profile_filter: Option<String>,
    cx: &Context<RootView>,
) -> AnyElement {
    let song_id = row.song_id.clone();
    let recordings_song_id = row.song_id.clone();
    let artist = if row.artist.is_empty() {
        "未知歌手".to_string()
    } else {
        row.artist.clone()
    };
    let profile = if row.best_profile.is_empty() {
        "—".to_string()
    } else {
        row.best_profile.clone()
    };

    div()
        .id(SharedString::from(format!("lb-overall-{}", row.song_id)))
        .flex()
        .w_full()
        .items_center()
        .h(px(LEADERBOARD_ROW_HEIGHT))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgba((theme.border << 8) | 0x40))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_click(cx.listener(move |view, _event, _window, cx| {
            view.open_leaderboard_song(song_id.clone(), cx);
        }))
        .child(leaderboard_rank(theme, row.rank))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .truncate()
                .child(row.title.clone()),
        )
        .child(
            div()
                .w(px(LB_ARTIST_WIDTH))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .truncate()
                .child(artist),
        )
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .child(score_short(row.best_points, row.best_max_points)),
        )
        .child(
            div()
                .w(px(LB_COUNT_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(row.plays.to_string()),
        )
        .when(show_profiles, |this| {
            this.child(
                div()
                    .w(px(LB_PROFILE_WIDTH))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(theme.muted))
                    .truncate()
                    .child(profile),
            )
        })
        .child(
            div()
                .w(px(LB_DATE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(format_score_date(row.last_played)),
        )
        .child(leaderboard_work_button(
            format!("lb-overall-recordings-{}", row.song_id),
            theme,
            cx,
            move |view, cx| {
                view.open_leaderboard_recordings(
                    recordings_song_id.clone(),
                    profile_filter.clone(),
                    cx,
                );
            },
        ))
        .into_any_element()
}

fn leaderboard_song_header(theme: Theme, show_profiles: bool) -> AnyElement {
    div()
        .flex()
        .w_full()
        .items_center()
        .h(px(30.0))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgb(theme.border))
        .text_xs()
        .text_color(rgb(theme.muted))
        .child(div().w(px(LB_RANK_WIDTH)).child("排名"))
        .child(div().flex_1().min_w(px(0.0)).child(if show_profiles {
            "演唱者"
        } else {
            "我的最佳"
        }))
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("最佳"),
        )
        .child(
            div()
                .w(px(LB_COUNT_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("录音数"),
        )
        .child(
            div()
                .w(px(LB_DATE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("最近"),
        )
        .child(
            div()
                .w(px(LB_ACTION_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("操作"),
        )
        .into_any_element()
}

fn leaderboard_song_row(
    theme: Theme,
    row: &LeaderboardSongRow,
    active: bool,
    show_profiles: bool,
    song_id: String,
    cx: &Context<RootView>,
) -> AnyElement {
    let profile = row.profile.clone();
    let record_profile = row.profile.clone();
    let profile_label = if !show_profiles {
        "我的最佳".to_string()
    } else if active {
        format!("{}（当前）", row.profile)
    } else {
        row.profile.clone()
    };

    div()
        .id(SharedString::from(format!("lb-song-{}", row.profile)))
        .flex()
        .w_full()
        .items_center()
        .h(px(LEADERBOARD_ROW_HEIGHT))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgba((theme.border << 8) | 0x40))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_click(cx.listener(move |view, _event, _window, cx| {
            view.set_leaderboard_profile(Some(profile.clone()), cx);
        }))
        .child(leaderboard_rank(theme, row.rank))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .truncate()
                .child(profile_label),
        )
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .child(score_short(row.points, row.max_points)),
        )
        .child(
            div()
                .w(px(LB_COUNT_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(row.plays.to_string()),
        )
        .child(
            div()
                .w(px(LB_DATE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(format_score_date(row.last_played)),
        )
        .child(leaderboard_work_button(
            format!("lb-song-recordings-{}", row.profile),
            theme,
            cx,
            move |view, cx| {
                view.open_leaderboard_recordings(song_id.clone(), Some(record_profile.clone()), cx);
            },
        ))
        .into_any_element()
}

fn leaderboard_history_header(theme: Theme, show_profiles: bool) -> AnyElement {
    div()
        .flex()
        .w_full()
        .items_center()
        .h(px(30.0))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgb(theme.border))
        .text_xs()
        .text_color(rgb(theme.muted))
        .child(div().w(px(LB_DATE_WIDTH)).child("时间"))
        .child(div().flex_1().min_w(px(0.0)).child("歌曲"))
        .child(div().w(px(LB_ARTIST_WIDTH)).flex_shrink_0().child("歌手"))
        .when(show_profiles, |this| {
            this.child(
                div()
                    .w(px(LB_PROFILE_WIDTH))
                    .flex_shrink_0()
                    .child("演唱者"),
            )
        })
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("得分"),
        )
        .child(
            div()
                .w(px(LB_ACTION_WIDTH))
                .flex_shrink_0()
                .text_right()
                .child("操作"),
        )
        .into_any_element()
}

fn leaderboard_history_row(
    theme: Theme,
    row: &LeaderboardHistoryRow,
    show_profiles: bool,
    cx: &Context<RootView>,
) -> AnyElement {
    let song_id = row.song_id.clone();
    let record_id = row.recording_id.clone();
    let artist = if row.artist.is_empty() {
        "未知歌手".to_string()
    } else {
        row.artist.clone()
    };

    div()
        .id(SharedString::from(format!(
            "lb-history-{}-{}-{}-{}",
            row.played_at, row.profile, row.song_id, row.points
        )))
        .flex()
        .w_full()
        .items_center()
        .h(px(LEADERBOARD_ROW_HEIGHT))
        .px(px(32.0))
        .border_b_1()
        .border_color(rgba((theme.border << 8) | 0x40))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_click(cx.listener(move |view, _event, _window, cx| {
            view.open_leaderboard_song(song_id.clone(), cx);
        }))
        .child(
            div()
                .w(px(LB_DATE_WIDTH))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(format_score_date(row.played_at)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .truncate()
                .child(row.title.clone()),
        )
        .child(
            div()
                .w(px(LB_ARTIST_WIDTH))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .truncate()
                .child(artist),
        )
        .when(show_profiles, |this| {
            this.child(
                div()
                    .w(px(LB_PROFILE_WIDTH))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(theme.muted))
                    .truncate()
                    .child(row.profile.clone()),
            )
        })
        .child(
            div()
                .w(px(LB_SCORE_WIDTH))
                .flex_shrink_0()
                .text_right()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .child(score_short(row.points, row.max_points)),
        )
        .child(leaderboard_work_button(
            format!("lb-history-recordings-{}", row.recording_id),
            theme,
            cx,
            move |view, cx| match view.recordings_store.find(&record_id).cloned() {
                Some(recording) => view.open_works_recording(recording, cx),
                None => {
                    view.status_line.info("没有找到这条录音".to_string());
                    cx.notify();
                }
            },
        ))
        .into_any_element()
}

fn format_score_date(played_at: u64) -> String {
    if played_at == 0 {
        "—".to_string()
    } else {
        format_date(played_at.saturating_mul(1000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_labels_cover_every_range() {
        assert_eq!(leaderboard_range_label(LeaderboardRange::All), "全部时间");
        assert_eq!(leaderboard_range_label(LeaderboardRange::Days7), "近 7 天");
        assert_eq!(
            leaderboard_range_label(LeaderboardRange::Days30),
            "近 30 天"
        );
    }
}
