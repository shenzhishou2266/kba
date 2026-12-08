//! Sing screen: picker, stage, pitch graph, lyrics, mixer and review.

use super::super::*;

use super::super::sing_stage::{lyric_window, window_range};
use super::kit;
use crate::requests::Resource;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollHandle, Window, canvas, div, point, px, quad, rgb, rgba, size,
    transparent_black, uniform_list,
};
use kba_audio::{PlayerStatus, SaveStage};
use kba_core::LyricSegment;
use kba_core::pitch::{frequency_to_semitone, note_name};
use kba_core::scoring::{LineResult, LineState};
use kba_ui::button::{ButtonKind, ButtonSpec};
use kba_ui::theme::Theme;
use kba_ui::widgets as ui;

use super::{
    SongRowMode, active_lyric_index, display_artist, format_duration, grade_text,
    library_row_frame, library_song_row, lyric_gap_caption, score_detail, score_points,
    score_short, sing_header_button, song_table_header,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingMainIcon {
    Label(&'static str),
    Pause,
    Play,
}

/// Five full rows: with the active row centred in the viewport, a viewport of
/// exactly five row heights shows `active - 2 ..= active + 2` without clipping
/// the first or last row. Fewer rows leave the top/bottom rows half cut off.
const LYRIC_VISIBLE_LINES: f32 = 5.0;
const LYRIC_VIEWPORT_HEIGHT: f32 = LYRIC_LINE_HEIGHT * LYRIC_VISIBLE_LINES;
/// Keep a little lead before the first lyric, matching Nightingale's skip-intro.
const INTRO_SKIP_LEAD_MS: u64 = 3_000;
/// Let the last note ring for a moment before offering to skip the outro.
const OUTRO_SKIP_LEAD_MS: u64 = 1_000;
/// Credit labels at the start of most LRC files ("词：…", "编曲/混音：…",
/// "Lyrics by：…"). Those timed lines are metadata, not lyrics to sing, so they
/// must not become the intro target.
const LYRIC_CREDIT_MARKERS: &[&str] = &[
    "词",
    "曲",
    "编曲",
    "制作",
    "混音",
    "母带",
    "录音",
    "出品",
    "发行",
    "监制",
    "统筹",
    "策划",
    "企划",
    "宣发",
    "宣传",
    "推广",
    "营销",
    "演唱",
    "原唱",
    "和声",
    "和音",
    "伴唱",
    "吉他",
    "贝斯",
    "弦乐",
    "钢琴",
    "配唱",
    "人声",
    "商务",
    "艺人",
    "鸣谢",
    "总监",
    "项目",
    "二胡",
    "笛子",
    "小号",
    "提琴",
    "昆曲",
    "念白",
    "电吹管",
    "lyrics",
    "lyricist",
    "composed",
    "composer",
    "written",
    "produced",
    "arranged",
    "producer",
    "vocal",
    "music",
    "mix",
    "master",
    "guitar",
    "bass",
];
/// Pitch graph keeps the last few seconds of reference and microphone pitch.
const PITCH_HISTORY_MS: u64 = 10_000;
const PITCH_GRAPH_HEIGHT: f32 = 56.0;
impl RootView {
    /// Seeking during a review keeps the whole graph; seeking while singing
    /// only drops the part that is about to be re-recorded.
    pub(crate) fn prepare_pitch_for_seek(&mut self, target_ms: u64) {
        self.sing_stage.set_pitch_capture_gate_ms(None);
        if self.main.snapshot().take.pending.is_none() {
            self.sing_stage.trim_from(target_ms);
        }
    }

    /// Replays the run-up without touching the earlier recording, then starts
    /// recording again from the line start.
    pub(crate) fn resume_recording_take(&mut self) -> bool {
        let Some((pre_roll, line_start)) = self
            .sing_stage
            .resume_line_targets(self.main.snapshot().transport.position_ms)
        else {
            return false;
        };
        if pre_roll >= self.main.snapshot().transport.position_ms {
            return false;
        }
        self.sing_stage.trim_from(line_start);
        self.sing_stage
            .set_pitch_capture_gate_ms((pre_roll < line_start).then_some(line_start));
        let Some(player) = self.main.player() else {
            return false;
        };
        player.resume_recording(pre_roll, line_start);
        true
    }

    pub(crate) fn rewind_to_resume_line(&mut self) -> bool {
        let Some((pre_roll, _)) = self
            .sing_stage
            .resume_line_targets(self.main.snapshot().transport.position_ms)
        else {
            return false;
        };
        if pre_roll >= self.main.snapshot().transport.position_ms {
            return false;
        }
        self.seek_to(pre_roll);
        true
    }

    fn set_mixer_value(&mut self, target: MixerTarget, value: f32) {
        match target {
            MixerTarget::Gain(channel) => self.set_gain(channel, value),
            MixerTarget::Review(channel) => self.set_review_gain(channel, value),
        }
    }

    fn toggle_readings(&mut self, cx: &mut Context<Self>) {
        self.sing_stage.toggle_readings();
        self.close_overlay(OverlayId::SingMenu);
        cx.notify();
    }

    fn adjust_key_shift(&mut self, delta: i32) {
        let next = self
            .audio_prefs
            .adjust_key_shift(delta, self.main.snapshot());
        self.main.set_key_shift(next);
    }

    fn save_take(&mut self) {
        let Some(player) = self.main.player() else {
            return;
        };
        player.save_take();
        self.status_line.info("正在保存录音…".to_string());
    }

    fn discard_take(&mut self) {
        let Some(player) = self.main.player() else {
            return;
        };
        player.discard_take();
        self.status_line.info("已放弃本次录音".to_string());
    }

    pub(crate) fn start_recording(&mut self) {
        if self.main.snapshot().take.recording || !self.main.snapshot().microphone.available {
            return;
        }
        self.begin_recording();
    }

    fn begin_recording(&mut self) {
        let Some((id, title, artist)) = self
            .catalog
            .selected_song()
            .map(|song| (song.id.clone(), song.title.clone(), song.artist.clone()))
        else {
            return;
        };
        self.audio_prefs
            .set_review_gain(ReviewChannel::Backing, 1.0);
        self.audio_prefs.set_review_gain(ReviewChannel::Vocal, 1.0);
        self.sing_stage.clear_graph();

        let Some(player) = self.main.player() else {
            self.status_line.error("音频还没有加载".to_string());
            return;
        };
        let (review_backing, review_vocal) = self.audio_prefs.review_gains(self.main.snapshot());
        player.set_review_gains(review_backing, review_vocal);
        let profile = self.recordings_store.active_profile().to_string();
        player.start_recording(kba_bridge::recordings_dir(), id, profile, title, artist);
        self.status_line.clear();
    }

    fn restart_song(&mut self) {
        self.sing_stage.clear_graph();
        let Some(player) = self.main.player() else {
            return;
        };
        player.stop();
        player.discard_take();
        player.seek(0);
        if self.main.snapshot().microphone.available {
            self.begin_recording();
        } else {
            player.play();
        }
        self.status_line.info("已从头开始".to_string());
    }

    /// Ends the performance. `full_song` is true for a normal finish (skip
    /// outro or natural end), false when the singer ends early.
    fn stop_performance(&mut self, full_song: bool) -> bool {
        if self.main.snapshot().take.saving {
            return false;
        }
        let Some(player) = self.main.player() else {
            return false;
        };
        let was_recording = self.main.snapshot().take.recording;
        if full_song {
            player.stop_full_song();
        } else {
            player.stop();
        }
        if !was_recording {
            self.status_line.info("已结束演唱".to_string());
        }
        self.close_overlay(OverlayId::SingMenu);
        self.close_overlay(OverlayId::Mixer);
        true
    }

    fn complete_song(&mut self) {
        self.stop_performance(false);
    }

    pub(crate) fn cancel_save_prompt(&mut self, cx: &mut Context<Self>) {
        self.close_overlay(OverlayId::SavePrompt);
        cx.notify();
    }

    fn resolve_save_prompt(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.save_prompt.take() else {
            self.overlays.close(OverlayId::SavePrompt);
            return;
        };
        self.overlays.close(OverlayId::SavePrompt);

        if let Some(player) = self.main.player() {
            if save {
                // Stop first so an in-progress recording is finished and
                // parked; SaveTake then writes that take. The audio thread
                // processes commands in order.
                player.stop();
                player.save_take();
                self.status_line.info("正在保存录音…".to_string());
            } else {
                player.stop();
                player.discard_take();
                self.status_line.info("已放弃本次录音".to_string());
            }
        }

        match target {
            PendingLeave::SingPicker => self.leave_sing_picker(cx),
            PendingLeave::Library => self.leave_library(false, cx),
            PendingLeave::Leaderboard => self.leave_leaderboard(cx),
            PendingLeave::Works => self.leave_works(cx),
            PendingLeave::Settings => self.leave_settings(cx),
            PendingLeave::Exit => window.remove_window(),
        }
    }

    /// Seeks just before the first lyric, matching the lead-in used by the
    /// skip-intro button in Nightingale.
    fn skip_intro(&mut self) {
        if self.main.player().is_none() {
            return;
        }
        let song_title = self.catalog.selected_song().map(|song| song.title.clone());
        let Some((first_lyric_ms, _)) =
            lyric_bounds(self.sing_stage.lyrics(), song_title.as_deref())
        else {
            return;
        };
        let target = first_lyric_ms.saturating_sub(INTRO_SKIP_LEAD_MS);
        if self.main.snapshot().take.recording {
            // While recording, a plain seek is clamped to the take start (the
            // moment the user pressed start). Rebase the take to the intro
            // target so "skip intro" actually lands there instead of staying
            // at the click position.
            self.sing_stage.trim_from(target);
            self.sing_stage.set_pitch_capture_gate_ms(None);
            if let Some(player) = self.main.player() {
                player.restart_take_from(target);
            }
        } else {
            self.seek_to(target);
        }
        self.status_line.info("已跳过前奏".to_string());
    }

    /// Ends the performance at the outro so the result screen can open, even
    /// when the singer is not recording.
    fn skip_outro(&mut self) {
        if self.stop_performance(true) {
            self.status_line
                .info("已跳过尾奏，本次演唱结束".to_string());
        }
    }

    fn sing_scroll_handle(&self) -> ScrollHandle {
        self.browser.sing_scroll.0.borrow().base_handle.clone()
    }

    pub(crate) fn render_sing_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let ready_count = self.catalog.sing_rows().len();

        let list: AnyElement = if ready_count == 0 {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_1()
                .gap(px(10.0))
                .child(
                    div()
                        .text_lg()
                        .text_color(rgb(theme.muted))
                        .child("还没有可演唱的歌曲"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme.muted))
                        .child("先到“曲库”选择歌曲并完成分析，这里会自动出现带伴奏的歌单。"),
                )
                .into_any_element()
        } else {
            uniform_list(
                "sing-picker-list",
                ready_count,
                cx.processor(|view: &mut RootView, range: Range<usize>, _window, cx| {
                    let playing_id = if view.main.snapshot().transport.playing {
                        view.main.song_id().map(str::to_string)
                    } else {
                        None
                    };
                    range
                        .map(|row_index| {
                            let index = view.catalog.sing_rows()[row_index];
                            let song = &view.catalog.songs()[index];
                            library_row_frame(library_song_row(
                                view.theme,
                                song,
                                row_index + 1,
                                view.catalog.selected_id() == Some(song.id.as_str()),
                                playing_id.as_deref() == Some(song.id.as_str()),
                                SongRowMode::SingPicker,
                                cx,
                            ))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .px(px(16.0))
            .pb(px(16.0))
            .track_scroll(self.browser.sing_scroll.clone())
            .into_any_element()
        };

        let list_area = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .child(list)
            .child(self.render_list_scrollbar(self.sing_scroll_handle(), cx));

        div()
            .flex()
            .flex_col()
            .flex_1()
            .bg(rgb(theme.background))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_end()
                    .justify_between()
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
                                    .child("演唱歌单"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme.muted))
                                    .child("只列出已分析、已有伴奏和原唱音轨的歌曲。"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .child(format!("{} 首可唱", ready_count)),
                            )
                            .child(button(
                                theme,
                                ButtonSpec::label(
                                    "sing-picker-leaderboard",
                                    ButtonKind::Action,
                                    "排行榜",
                                ),
                                cx,
                                |view, cx| view.go_leaderboard(cx),
                            )),
                    ),
            )
            .child(song_table_header(theme))
            .child(list_area)
            .into_any_element()
    }

    pub(crate) fn render_sing(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(song) = self.catalog.selected_song() else {
            return div().flex_1().into_any_element();
        };
        let guide_on = self.audio_prefs.intended_gains().guide > 0.0;
        let saving = self.main.snapshot().take.saving;
        let reviewing = self.main.snapshot().take.pending.is_some();
        let stage_status = self.status_line.message();
        let position_ms = self.main.snapshot().transport.position_ms;
        // During review the transport follows the take's own range: an early
        // finish is as long as what was actually sung, not the whole song.
        let (transport_position_ms, transport_duration_ms) = self
            .main
            .snapshot()
            .take
            .pending
            .as_ref()
            .map(|take| {
                (
                    position_ms.saturating_sub(take.preview_start_ms),
                    take.preview_end_ms.saturating_sub(take.preview_start_ms),
                )
            })
            .unwrap_or((position_ms, self.main.snapshot().transport.duration_ms));
        let lyric_bounds = lyric_bounds(self.sing_stage.lyrics(), Some(song.title.as_str()));
        let show_skip_intro = !reviewing
            && lyric_bounds.is_some_and(|(first_lyric_ms, _)| {
                position_ms < first_lyric_ms.saturating_sub(INTRO_SKIP_LEAD_MS)
            });
        let show_skip_outro = !reviewing
            && lyric_bounds.is_some_and(|(_, last_lyric_ms)| {
                position_ms > last_lyric_ms.saturating_add(OUTRO_SKIP_LEAD_MS)
            });
        let gap_caption = lyric_gap_caption(
            self.sing_stage.lyrics(),
            position_ms.min(u32::MAX as u64) as u32,
        );
        let ready = self.main.snapshot().transport.status == PlayerStatus::Ready && !saving;
        let can_restart = ready && self.main.snapshot().transport.duration_ms > 0;
        let can_finish = !saving
            && !reviewing
            && (self.main.snapshot().take.recording
                || self.main.snapshot().take.pending.is_some()
                || self.main.snapshot().transport.playing
                || self.main.snapshot().transport.position_ms > 0);
        let main_icon = if self.main.snapshot().transport.playing {
            SingMainIcon::Pause
        } else if self.main.snapshot().take.recording
            || self.main.snapshot().transport.position_ms > 0
        {
            SingMainIcon::Play
        } else {
            SingMainIcon::Label("演唱")
        };

        let controls = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(24.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(12.0))
                    .w(px(190.0))
                    .child(ui::pill(
                        "sing-guide",
                        theme,
                        "领唱",
                        guide_on,
                        !reviewing,
                        None,
                        cx.listener(|view, _event, _window, _cx| view.toggle_guide()),
                    ))
                    .child(ui::pill(
                        "sing-mixer",
                        theme,
                        "调音台",
                        self.overlays.is_open(OverlayId::Mixer) && !reviewing,
                        !reviewing,
                        None,
                        cx.listener(|view, _event, _window, cx| {
                            view.toggle_overlay(OverlayId::Mixer);
                            cx.notify();
                        }),
                    )),
            )
            .child(sing_main_button(theme, main_icon, ready, cx, |view, _| {
                view.toggle_play();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap(px(12.0))
                    .w(px(190.0))
                    .child(ui::pill(
                        "sing-restart",
                        theme,
                        "重唱",
                        false,
                        can_restart,
                        None,
                        cx.listener(|view, _event, _window, _cx| view.restart_song()),
                    ))
                    .child(ui::pill(
                        "sing-finish",
                        theme,
                        "完成",
                        false,
                        can_finish,
                        None,
                        cx.listener(|view, _event, _window, _cx| view.complete_song()),
                    )),
            );

        let action_area: AnyElement = if reviewing {
            self.render_review_panel(false, cx)
        } else {
            controls.into_any_element()
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .bg(rgb(theme.background))
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .pt(px(52.0))
                    .pb(px(14.0))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w(px(0.0))
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(96.0))
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .truncate()
                                    .child(song.title.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .truncate()
                                    .child(display_artist(song)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .h(px(30.0))
                                    .mt(px(8.0))
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.0))
                                    .when(show_skip_intro, |this| {
                                        this.child(button(
                                            theme,
                                            ButtonSpec::label(
                                                "skip-intro",
                                                ButtonKind::Action,
                                                "跳过前奏",
                                            ),
                                            cx,
                                            |view, _| view.skip_intro(),
                                        ))
                                    })
                                    .when(show_skip_outro, |this| {
                                        this.child(button(
                                            theme,
                                            ButtonSpec::label(
                                                "skip-outro",
                                                ButtonKind::Action,
                                                "跳过尾奏",
                                            ),
                                            cx,
                                            |view, _| view.skip_outro(),
                                        ))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(12.0))
                            .left(px(12.0))
                            .child(sing_header_button(
                                "leave-sing",
                                theme,
                                "<",
                                cx,
                                |view, cx| view.go_sing_picker(cx),
                            )),
                    )
                    .child(div().absolute().top(px(12.0)).right(px(12.0)).child(
                        sing_header_button("sing-menu-button", theme, "⋯", cx, |view, cx| {
                            view.toggle_overlay(OverlayId::SingMenu);
                            cx.notify();
                        }),
                    )),
            )
            .child(self.render_lyrics(cx))
            .child(self.render_pitch_graph())
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .flex_col()
                    .gap(px(10.0))
                    .px(px(32.0))
                    .pt(px(8.0))
                    .pb(px(12.0))
                    .bg(rgb(theme.background))
                    .child(
                        div()
                            .flex()
                            .h(px(20.0))
                            .w_full()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme.accent))
                                    .child(gap_caption.clone().unwrap_or_default()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(44.0))
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .child(format_duration(transport_position_ms)),
                            )
                            .child(self.render_seek_bar(PlaybackTarget::Sing, cx))
                            .child(
                                div()
                                    .w(px(44.0))
                                    .text_right()
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .child(format_duration(transport_duration_ms)),
                            ),
                    )
                    .child(action_area),
            )
            .when(
                self.overlays.is_open(OverlayId::Mixer) && !reviewing,
                |this| this.child(self.render_mixer_overlay(cx)),
            )
            .when(stage_status.is_some(), |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .flex()
                        .justify_center()
                        .px(px(24.0))
                        .child(self.render_status_pill(stage_status.unwrap_or_default())),
                )
            })
            .into_any_element()
    }

    pub(crate) fn render_pitch_graph(&self) -> AnyElement {
        let theme = self.theme;
        let points = self.sing_stage.points();
        let reference_track = self.sing_stage.track();
        let reference_loaded = self.sing_stage.is_loaded();
        // An empty precomputed track (for example when the analyzer produced
        // no usable vocal pitch) must not hide the reference captured live.
        let has_reference_track = reference_loaded && !reference_track.is_empty();
        let key_shift = self.main.snapshot().mix.key_shift;
        let latest_ms = self.main.snapshot().transport.position_ms;
        let reviewing = self.main.snapshot().take.pending.is_some();
        // A finished take can be reviewed even if the microphone is no longer
        // available (or was never available when remixing a saved work).
        let available = self.main.snapshot().pitch.available || reviewing;
        let is_guide = self.main.snapshot().pitch.reference_is_guide;
        let score = self.main.snapshot().score.summary.clone();
        let note = self
            .main
            .snapshot()
            .pitch
            .mic_hz
            .map(note_name)
            .unwrap_or_else(|| "--".to_string());
        let score_text = if available && score.max_points > 0 {
            score_points(score.points, score.max_points)
        } else {
            "--".to_string()
        };
        let grade = if available && score.max_points > 0 {
            grade_text(score.percentage_bp)
        } else {
            "--"
        };
        let hint = if !available {
            "等待麦克风".to_string()
        } else if !reference_loaded {
            "正在分析原唱音高…".to_string()
        } else if reference_track.is_empty() {
            "未检测到原唱音高".to_string()
        } else if points.is_empty() {
            "开始演唱后显示".to_string()
        } else if reviewing {
            "回放音高".to_string()
        } else if !is_guide {
            "无原唱轨，本次不计分".to_string()
        } else {
            "实时音高".to_string()
        };

        let span_ms = PITCH_HISTORY_MS as i64;
        let origin_ms = latest_ms as i64 - span_ms / 2;
        let end_ms = origin_ms + span_ms;
        let key_ratio = 2.0_f32.powf(key_shift as f32 / 12.0);
        let reference_points: Vec<(u64, f32)> = if has_reference_track {
            let range = window_range(reference_track, origin_ms, end_ms, |point| {
                point.position_ms
            });
            reference_track[range]
                .iter()
                .filter_map(|point| point.hz.map(|hz| (point.position_ms, hz * key_ratio)))
                .collect()
        } else {
            Vec::new()
        };
        let reference_points = if reference_points.is_empty() {
            // No precomputed value in this window: fall back to the reference
            // captured with the singer's own points so review still shows the
            // original melody.
            let range = window_range(points, origin_ms, end_ms, |point| point.position_ms);
            points[range]
                .iter()
                .filter_map(|point| point.reference_hz.map(|hz| (point.position_ms, hz)))
                .collect()
        } else {
            reference_points
        };
        // The guide may look ahead, but never show the singer's own pitch from
        // after the current playhead; seeking back would otherwise reveal
        // future bars before they are reached.
        let user_end_ms = end_ms.min(latest_ms as i64);
        let user_range = window_range(points, origin_ms, user_end_ms, |point| point.position_ms);
        let user_points: Vec<(u64, f32)> = points[user_range]
            .iter()
            .filter_map(|point| point.mic_hz.map(|hz| (point.position_ms, hz)))
            .collect();

        let mut centers: Vec<f32> = reference_points
            .iter()
            .map(|(_, hz)| frequency_to_semitone(*hz))
            .collect();
        if centers.is_empty() {
            centers = user_points
                .iter()
                .map(|(_, hz)| frequency_to_semitone(*hz))
                .collect();
        }
        let semitone_axis = if centers.is_empty() {
            None
        } else {
            centers.sort_by(f32::total_cmp);
            let center = centers[centers.len() / 2];
            Some((center - 12.0, center + 12.0))
        };

        let graph: AnyElement = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let left = f32::from(bounds.origin.x);
                let top = f32::from(bounds.origin.y);
                let width = f32::from(bounds.size.width).max(1.0);
                let height = f32::from(bounds.size.height).max(1.0);

                for line in 0..=2 {
                    let y = top + height * line as f32 / 2.0;
                    window.paint_quad(quad(
                        Bounds::new(point(px(left), px(y)), size(px(width), px(1.0))),
                        px(0.0),
                        rgba((theme.muted << 8) | 0x24),
                        px(0.0),
                        transparent_black(),
                        Default::default(),
                    ));
                }

                let Some((min_semitone, max_semitone)) = semitone_axis else {
                    return;
                };
                let bar_width = (width / 110.0).clamp(2.0, 6.0);

                // The singer's pitch is the bar chart. The guide is only a
                // small marker on top of it, so the two colours do not merge
                // into one hard-to-read block.
                paint_pitch_bars(
                    window,
                    &user_points,
                    left,
                    top,
                    width,
                    height,
                    origin_ms,
                    span_ms,
                    min_semitone,
                    max_semitone,
                    bar_width,
                    (theme.accent << 8) | 0xdd,
                );
                paint_pitch_markers(
                    window,
                    &reference_points,
                    left,
                    top,
                    width,
                    height,
                    origin_ms,
                    span_ms,
                    min_semitone,
                    max_semitone,
                    bar_width,
                    theme.pitch_reference,
                );

                let center_x = left + width / 2.0;
                window.paint_quad(quad(
                    Bounds::new(point(px(center_x), px(top)), size(px(1.0), px(height))),
                    px(0.0),
                    rgba((theme.text << 8) | 0x76),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));
            },
        )
        .h(px(PITCH_GRAPH_HEIGHT))
        .w_full()
        .into_any_element();

        div()
            .flex_shrink_0()
            .w_full()
            .px(px(32.0))
            .pb(px(2.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .w_full()
                    .p(px(8.0))
                    .rounded(px(10.0))
                    .bg(rgba((theme.surface << 8) | 0xe6))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .w_full()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(theme.text))
                                            .child("音高"),
                                    )
                                    .child(pitch_legend(theme, "原唱", theme.pitch_reference))
                                    .child(pitch_legend(theme, "你", theme.accent))
                                    .child(
                                        div().text_xs().text_color(rgb(theme.muted)).child(hint),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme.muted))
                                            .child(format!("{note}  {grade}")),
                                    )
                                    .child(
                                        div().text_xs().text_color(rgb(theme.muted)).child("评分"),
                                    )
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(if available {
                                                theme.accent
                                            } else {
                                                theme.muted
                                            }))
                                            .child(score_text),
                                    ),
                            ),
                    )
                    .child(graph),
            )
            .into_any_element()
    }

    pub(crate) fn render_review_panel(&self, remix: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(take) = self.main.snapshot().take.pending.as_ref() else {
            return div().into_any_element();
        };
        let saving = self.main.snapshot().take.saving;
        let previewing =
            self.main.snapshot().take.previewing && self.main.snapshot().transport.playing;
        let (review_backing_gain, review_vocal_gain) =
            self.audio_prefs.review_gains(self.main.snapshot());
        let score_text = if remix {
            self.works_panel
                .remix_work()
                .map(|work| score_detail(work.points, work.max_points))
                .unwrap_or_else(|| "未评分".to_string())
        } else {
            let score = self.main.snapshot().score.summary.clone();
            if score.max_points > 0 {
                score_detail(score.points, score.max_points)
            } else {
                "--".to_string()
            }
        };
        let heading = if remix {
            "重混预览"
        } else {
            "本次演唱完成"
        };
        let score_label = if remix { "原曲得分" } else { "得分" };
        let best_text = if remix {
            "保存会生成一条新作品".to_string()
        } else {
            self.catalog
                .selected_song()
                .and_then(|song| self.recordings_store.best_for(&song.id))
                .map(|(points, max)| format!("本曲最佳 {}", score_short(points, max)))
                .unwrap_or_else(|| "本曲最佳 --".to_string())
        };
        let saving_label = if remix {
            "正在保存新作品"
        } else {
            "正在保存录音"
        };
        let mut weak_lines: Vec<&LineResult> = take
            .score
            .lines
            .iter()
            .filter(|line| matches!(line.state, LineState::Scored) && line.points < 80)
            .collect();
        weak_lines.sort_by_key(|line| line.points);
        let weak_text = weak_lines
            .iter()
            .take(3)
            .map(|line| format!("第{}句", line.index + 1))
            .collect::<Vec<_>>()
            .join("、");

        let info: AnyElement = if saving {
            let progress = self.main.snapshot().take.save_progress.min(100);
            let stage = match self.main.snapshot().take.save_stage {
                SaveStage::Mixing => "混音",
                SaveStage::WritingWav => "写入音频",
                SaveStage::EncodingFlac => "FLAC 编码",
                SaveStage::Finishing => "收尾",
            };
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .w(px(190.0))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .child(saving_label),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.accent))
                        .child(format!("{stage} · {progress}%")),
                )
                .child(
                    div()
                        .h(px(5.0))
                        .w_full()
                        .rounded(px(2.5))
                        .bg(rgb(theme.border))
                        .child(
                            div()
                                .h_full()
                                .w(px(190.0 * progress as f32 / 100.0))
                                .rounded(px(2.5))
                                .bg(rgb(theme.accent)),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .w(px(190.0))
                .child(div().text_sm().font_weight(FontWeight::BOLD).child(heading))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.accent))
                        .child(format!("{score_label} {score_text}")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .child(best_text),
                )
                .when(!weak_text.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child(format!("最需练 {weak_text}")),
                    )
                })
                .child(div().text_xs().text_color(rgb(theme.muted)).child(format!(
                    "起点 {} · 时长 {}",
                    format_duration(take.start_ms),
                    format_duration(take.duration_ms)
                )))
                .into_any_element()
        };

        div()
            .flex()
            .items_center()
            .gap(px(14.0))
            .w_full()
            .h(px(104.0))
            .px(px(14.0))
            .rounded(px(10.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(theme.border))
            .child(info)
            .child(self.render_mixer_slider_sized(
                "人声",
                review_vocal_gain,
                MixerTarget::Review(ReviewChannel::Vocal),
                3.0,
                150.0,
                cx,
            ))
            .child(self.render_mixer_slider_sized(
                "伴奏",
                review_backing_gain,
                MixerTarget::Review(ReviewChannel::Backing),
                2.0,
                150.0,
                cx,
            ))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(ui::pill(
                        "review-preview",
                        theme,
                        if previewing { "暂停回放" } else { "回放" },
                        false,
                        true,
                        Some(92.0),
                        cx.listener(|view, _event, _window, _cx| view.toggle_play()),
                    ))
                    .child(ui::pill(
                        "review-save",
                        theme,
                        if saving {
                            "保存中…"
                        } else if remix {
                            "保存新作品"
                        } else {
                            "保存录音"
                        },
                        true,
                        !saving,
                        Some(if remix { 108.0 } else { 96.0 }),
                        cx.listener(|view, _event, _window, _cx| view.save_take()),
                    ))
                    .child(ui::pill(
                        "review-discard",
                        theme,
                        "放弃",
                        false,
                        !saving,
                        Some(64.0),
                        cx.listener(|view, _event, _window, _cx| view.discard_take()),
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn render_save_prompt(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let exiting = self.save_prompt == Some(PendingLeave::Exit);
        let leave_label = if exiting {
            "保存并退出"
        } else {
            "保存并离开"
        };
        let discard_label = if exiting {
            "不保存并退出"
        } else {
            "不保存并离开"
        };

        kit::modal_scrim(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .w(px(460.0))
                .max_w(px(520.0))
                .p(px(26.0))
                .rounded(px(16.0))
                .bg(rgb(theme.surface))
                .border_1()
                .border_color(rgb(theme.accent))
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::BOLD)
                        .child("保存本次录音？"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme.muted))
                        .child("本次演唱还没有保存。只有点“保存”才会生成作品。"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .flex_wrap()
                        .w_full()
                        .child(ui::save_prompt_button(
                            "save-prompt-save",
                            theme,
                            leave_label,
                            true,
                            cx.listener(|view, _event, window, cx| {
                                view.resolve_save_prompt(true, window, cx)
                            }),
                        ))
                        .child(ui::save_prompt_button(
                            "save-prompt-discard",
                            theme,
                            discard_label,
                            false,
                            cx.listener(|view, _event, window, cx| {
                                view.resolve_save_prompt(false, window, cx)
                            }),
                        ))
                        .child(ui::save_prompt_button(
                            "save-prompt-cancel",
                            theme,
                            "取消",
                            false,
                            cx.listener(|view, _event, _window, cx| view.cancel_save_prompt(cx)),
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .text_center()
                        .child("“不保存”会丢弃录音并继续；“取消”会留在当前页面。"),
                )
                .into_any_element(),
        )
    }

    fn render_mixer_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .absolute()
            .left(px(32.0))
            .right(px(32.0))
            .bottom(px(154.0))
            .child(self.render_mixer(cx))
            .into_any_element()
    }

    fn render_mixer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gains = self.audio_prefs.intended_gains();
        let key_shift = self.audio_prefs.key_shift(self.main.snapshot());

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(28.0))
            .w_full()
            .px(px(20.0))
            .py(px(14.0))
            .rounded(px(10.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(theme.border))
            .child(self.render_mixer_slider(
                "人声",
                gains.microphone,
                MixerTarget::Gain(GainChannel::Microphone),
                3.0,
                cx,
            ))
            .child(self.render_mixer_slider(
                "伴奏",
                gains.instrumental,
                MixerTarget::Gain(GainChannel::Instrumental),
                2.0,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .w(px(170.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child("变调")
                            .child(if key_shift == 0 {
                                "0 半音".to_string()
                            } else {
                                format!("{:+} 半音", key_shift)
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(button(
                                theme,
                                ButtonSpec::label("key-down", ButtonKind::Action, "−").enabled(
                                    key_shift > -12
                                        && !self.main.snapshot().take.recording
                                        && !self.main.snapshot().take.saving,
                                ),
                                cx,
                                |view, cx| {
                                    view.adjust_key_shift(-1);
                                    cx.notify();
                                },
                            ))
                            .child(div().flex_1())
                            .child(button(
                                theme,
                                ButtonSpec::label("key-up", ButtonKind::Action, "+").enabled(
                                    key_shift < 12
                                        && !self.main.snapshot().take.recording
                                        && !self.main.snapshot().take.saving,
                                ),
                                cx,
                                |view, cx| {
                                    view.adjust_key_shift(1);
                                    cx.notify();
                                },
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_mixer_slider(
        &self,
        label: &'static str,
        value: f32,
        target: MixerTarget,
        max: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.render_mixer_slider_sized(label, value, target, max, 220.0, cx)
    }

    fn render_mixer_slider_sized(
        &self,
        label: &'static str,
        value: f32,
        target: MixerTarget,
        max: f32,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .w(px(width))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(theme.muted))
                    .child(label)
                    .child(format!("{:.0}%", value * 100.0)),
            )
            .child(self.render_slider_track(value, target, max, cx))
            .into_any_element()
    }

    fn render_slider_track(
        &self,
        value: f32,
        target: MixerTarget,
        max: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let entity = cx.entity();
        let dragging = self.sing_stage.mixer_drag() == Some(target);

        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let left = f32::from(bounds.origin.x) + 8.0;
                let width = (f32::from(bounds.size.width) - 16.0).max(1.0);
                let center_y = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
                let fraction = (value / max).clamp(0.0, 1.0);
                let knob_x = left + width * fraction;

                window.paint_quad(quad(
                    Bounds::new(
                        point(px(left), px(center_y - 2.0)),
                        size(px(width), px(4.0)),
                    ),
                    px(2.0),
                    rgba((theme.muted << 8) | 0x33),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));
                window.paint_quad(quad(
                    Bounds::new(
                        point(px(left), px(center_y - 2.0)),
                        size(px((knob_x - left).max(0.0)), px(4.0)),
                    ),
                    px(2.0),
                    rgb(theme.accent),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));
                window.paint_quad(quad(
                    Bounds::new(
                        point(px(knob_x - 7.0), px(center_y - 7.0)),
                        size(px(14.0), px(14.0)),
                    ),
                    px(999.0),
                    rgb(if dragging { theme.text } else { theme.accent }),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));

                let entity_down = entity.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, _, _, cx| {
                    if ev.button != MouseButton::Left {
                        return;
                    }
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    if x < left - 8.0 || x > left + width + 8.0 {
                        return;
                    }
                    if y < center_y - 14.0 || y > center_y + 14.0 {
                        return;
                    }
                    let next = ((x - left) / width).clamp(0.0, 1.0) * max;
                    entity_down.update(cx, |this, _| {
                        this.set_mixer_value(target, next);
                        this.sing_stage.set_mixer_drag(Some(target));
                    });
                    cx.notify(entity_down.entity_id());
                });

                let entity_move = entity.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, _, _, cx| {
                    if !ev.dragging() {
                        return;
                    }
                    if entity_move.read(cx).sing_stage.mixer_drag() != Some(target) {
                        return;
                    }
                    let x = f32::from(ev.position.x);
                    let next = ((x - left) / width).clamp(0.0, 1.0) * max;
                    entity_move.update(cx, |this, _| {
                        this.set_mixer_value(target, next);
                    });
                    cx.notify(entity_move.entity_id());
                });

                let entity_up = entity.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                    let was_dragging = entity_up.update(cx, |this, _| {
                        if this.sing_stage.mixer_drag() == Some(target) {
                            this.sing_stage.set_mixer_drag(None);
                            true
                        } else {
                            false
                        }
                    });
                    if was_dragging {
                        cx.notify(entity_up.entity_id());
                    }
                });
            },
        )
        .w_full()
        .h(px(26.0))
        .into_any_element()
    }

    pub(crate) fn render_sing_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let song_id = self.catalog.selected_id().unwrap_or_default();
        let leaderboard_song = song_id.to_string();
        let active = self
            .recordings_store
            .active_profile_name()
            .unwrap_or("未设置");
        let show_profiles = self.recordings_store.names().len() > 1;
        let best = self.recordings_store.best_for(song_id);
        let top_scores = self.recordings_store.top_for(song_id, 5);

        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.close_overlay(OverlayId::SingMenu);
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top(px(64.0))
                    .right(px(12.0))
                    .w(px(250.0))
                    .p(px(8.0))
                    .rounded(px(10.0))
                    .bg(rgb(theme.surface))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .occlude()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .when(show_profiles, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme.muted))
                                        .child(format!("演唱者：{active}")),
                                )
                            })
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme.text))
                                    .child(format!(
                                        "本曲最佳：{}",
                                        best.map(|(points, max)| score_short(points, max))
                                            .unwrap_or_else(|| "--".to_string())
                                    )),
                            ),
                    )
                    .when(show_profiles && !top_scores.is_empty(), |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .px(px(10.0))
                                .pb(px(8.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme.muted))
                                        .child("本曲排行"),
                                )
                                .children(top_scores.iter().map(|row| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.0))
                                        .text_xs()
                                        .child(
                                            div()
                                                .min_w(px(0.0))
                                                .truncate()
                                                .text_color(rgb(theme.muted))
                                                .child(format!("{}. {}", row.rank, row.profile)),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(rgb(theme.text))
                                                .child(score_short(row.points, row.max_points)),
                                        )
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("sing-menu-leaderboard")
                            .mx(px(8.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(5.0))
                            .text_xs()
                            .text_color(rgb(theme.accent))
                            .cursor_pointer()
                            .hover(|this| this.bg(rgb(theme.surface_raised)))
                            .on_click(cx.listener(move |view, _event, _window, cx| {
                                view.open_leaderboard_song(leaderboard_song.clone(), cx);
                            }))
                            .child("查看完整排行榜 →"),
                    )
                    .child(
                        div()
                            .mx(px(8.0))
                            .my(px(4.0))
                            .h(px(1.0))
                            .bg(rgb(theme.border)),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child("设置"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("sing-menu-readings")
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(5.0))
                                    .text_sm()
                                    .text_color(rgb(theme.text))
                                    .cursor_pointer()
                                    .hover(|this| this.bg(rgb(theme.surface_raised)))
                                    .on_click(cx.listener(|view, _event, _window, cx| {
                                        view.toggle_readings(cx);
                                    }))
                                    .child(format!(
                                        "注音：{}",
                                        if self.sing_stage.show_readings() {
                                            "开"
                                        } else {
                                            "关"
                                        }
                                    )),
                            )
                            .child(
                                div()
                                    .id("sing-menu-audio")
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(5.0))
                                    .text_sm()
                                    .text_color(rgb(theme.text))
                                    .cursor_pointer()
                                    .hover(|this| this.bg(rgb(theme.surface_raised)))
                                    .on_click(cx.listener(|view, _event, _window, cx| {
                                        view.open_audio_settings(cx);
                                    }))
                                    .child("音频设置（麦克风 / 延迟）"),
                            )
                            .child(sing_menu_placeholder(theme, "快捷键（即将上线）")),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_lyrics(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let loading = self.requests.is_loading(Resource::SingLyrics)
            && self.sing_stage.lyrics_for().is_none();

        if self.sing_stage.lyrics().is_empty() {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(32.0))
                .text_lg()
                .text_color(rgb(theme.muted))
                .child(if loading {
                    "正在加载歌词…"
                } else {
                    "暂无歌词（可在曲库重新分析或补充 LRC）"
                })
                .into_any_element();
        }

        let snapshot = self.main.snapshot();
        let position = snapshot.transport.position_ms.min(u32::MAX as u64) as u32;
        let active = active_lyric_index(self.sing_stage.lyrics(), position);

        let lyrics = self.sing_stage.lyrics();
        let score_lines = &snapshot.score.summary.lines;
        let window = lyric_window(active, lyrics.len());
        let mut lines: Vec<AnyElement> = Vec::with_capacity(window.len() + 4);
        lines.push(
            div()
                .flex_shrink_0()
                .h(px(LYRIC_CENTER_PAD))
                .w_full()
                .into_any_element(),
        );
        // Rows outside the window keep their space as spacers, so the total
        // scroll height matches the fully built list and `root.rs` can keep
        // centering on `LYRIC_CENTER_PAD + index * LYRIC_LINE_HEIGHT`.
        if window.start > 0 {
            lines.push(lyric_spacer(window.start));
        }
        for index in window.clone() {
            let segment = &lyrics[index];
            let line_score = score_lines.iter().find(|line| line.index == index);
            lines.push(lyric_line(
                theme,
                segment,
                active == Some(index),
                self.sing_stage.reading_visible(segment),
                line_score,
            ));
        }
        if window.end < lyrics.len() {
            lines.push(lyric_spacer(lyrics.len() - window.end));
        }
        lines.push(
            div()
                .flex_shrink_0()
                .h(px(LYRIC_CENTER_PAD))
                .w_full()
                .into_any_element(),
        );

        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .px(px(48.0))
            .child(
                div()
                    .id("sing-lyrics")
                    .flex()
                    .flex_col()
                    .w_full()
                    .h_full()
                    .max_h(px(LYRIC_VIEWPORT_HEIGHT))
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .track_scroll(self.sing_stage.lyrics_scroll())
                    .on_scroll_wheel(cx.listener(|view, _event, _window, cx| {
                        view.sing_stage
                            .set_lyrics_hold_until(Some(Instant::now() + Duration::from_secs(2)));
                        cx.notify();
                    }))
                    .children(lines),
            )
            .into_any_element()
    }
}
fn sing_main_button(
    theme: Theme,
    icon: SingMainIcon,
    enabled: bool,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    let content: AnyElement = match icon {
        SingMainIcon::Label(label) => div().child(label.to_string()).into_any_element(),
        SingMainIcon::Play => div().text_2xl().child("▶").into_any_element(),
        SingMainIcon::Pause => div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(5.0))
                    .h(px(24.0))
                    .rounded(px(2.5))
                    .bg(rgb(0xffffff)),
            )
            .child(
                div()
                    .w(px(5.0))
                    .h(px(24.0))
                    .rounded(px(2.5))
                    .bg(rgb(0xffffff)),
            )
            .into_any_element(),
    };

    button(
        theme,
        ButtonSpec::icon("sing-main", ButtonKind::PrimaryCircle, content)
            .enabled(enabled)
            .diameter(82.0),
        cx,
        handler,
    )
}

fn sing_menu_placeholder(theme: Theme, label: &'static str) -> AnyElement {
    div()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(5.0))
        .text_sm()
        .text_color(rgb(theme.muted))
        .opacity(0.55)
        .child(label.to_string())
        .into_any_element()
}

/// Stand-in for lyric rows outside the rendered window. Its height is exactly
/// what those rows would take, keeping the scrollable height (and therefore
/// `max_offset`) identical to the fully built list.
fn lyric_spacer(lines: usize) -> AnyElement {
    div()
        .flex_shrink_0()
        .h(px(lines as f32 * LYRIC_LINE_HEIGHT))
        .w_full()
        .into_any_element()
}

/// One row of the virtualised lyric list. Height must stay `LYRIC_LINE_HEIGHT`.
fn lyric_line(
    theme: Theme,
    segment: &LyricSegment,
    is_active: bool,
    show_readings: bool,
    line_score: Option<&LineResult>,
) -> AnyElement {
    let mut row = div()
        .relative()
        .flex()
        .flex_shrink_0()
        .h(px(LYRIC_LINE_HEIGHT))
        .w_full()
        .items_center()
        .justify_center()
        .px(px(64.0))
        .text_xl()
        .text_color(rgb(if is_active { theme.accent } else { theme.muted }))
        .when(is_active, |this| this.font_weight(FontWeight::BOLD))
        .child(
            if show_readings && segment.words.iter().any(|word| word.reading.is_some()) {
                div()
                    .flex()
                    .items_end()
                    .justify_center()
                    .gap(px(3.0))
                    .w_full()
                    .children(segment.words.iter().map(|word| {
                        let reading = word
                            .reading
                            .clone()
                            .unwrap_or_else(|| "\u{00A0}".to_string());
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(1.0))
                            .child(div().text_xs().child(reading))
                            .child(div().child(word.text.clone()))
                    }))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .text_center()
                    .truncate()
                    .child(segment.text.clone())
                    .into_any_element()
            },
        );
    if let Some(score) = line_score {
        let label = match score.state {
            LineState::Scored => Some(format!("+{}", score.points)),
            LineState::Missed => Some("未唱".to_string()),
            _ => None,
        };
        if let Some(label) = label {
            row = row.child(
                div()
                    .absolute()
                    .right(px(8.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if matches!(score.state, LineState::Scored) {
                        theme.accent
                    } else {
                        theme.muted
                    }))
                    .child(label),
            );
        }
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn paint_pitch_bars(
    window: &mut Window,
    points: &[(u64, f32)],
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    start_ms: i64,
    span_ms: i64,
    min_semitone: f32,
    max_semitone: f32,
    bar_width: f32,
    color: u32,
) {
    if span_ms <= 0 {
        return;
    }
    let span = span_ms as f32;
    let range = (max_semitone - min_semitone).max(1.0);
    let end_ms = start_ms.saturating_add(span_ms);
    let baseline = top + height;

    for (position_ms, hz) in points {
        let position = *position_ms as i64;
        if position < start_ms || position > end_ms {
            continue;
        }
        let x = left + ((position - start_ms) as f32 / span) * width;
        let normalized = ((frequency_to_semitone(*hz) - min_semitone) / range).clamp(0.0, 1.0);
        let y = top + (1.0 - normalized) * height;
        let bar_height = (baseline - y).max(0.0);
        if bar_height < 1.0 {
            continue;
        }
        window.paint_quad(quad(
            Bounds::new(
                point(px(x - bar_width / 2.0), px(y)),
                size(px(bar_width.max(1.0)), px(bar_height)),
            ),
            px(1.0),
            rgba(color),
            px(0.0),
            transparent_black(),
            Default::default(),
        ));
    }
}

/// Draws the guide pitch as a thin horizontal dash as wide as the singer's
/// bars. It stays readable above the bars without mixing the two colours into
/// a solid block.
#[allow(clippy::too_many_arguments)]
fn paint_pitch_markers(
    window: &mut Window,
    points: &[(u64, f32)],
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    start_ms: i64,
    span_ms: i64,
    min_semitone: f32,
    max_semitone: f32,
    bar_width: f32,
    color: u32,
) {
    if span_ms <= 0 {
        return;
    }
    let span = span_ms as f32;
    let range = (max_semitone - min_semitone).max(1.0);
    let end_ms = start_ms.saturating_add(span_ms);
    let marker_width = bar_width.max(2.0);
    let marker_height = 2.0;

    for (position_ms, hz) in points {
        let position = *position_ms as i64;
        if position < start_ms || position > end_ms {
            continue;
        }
        let x = left + ((position - start_ms) as f32 / span) * width;
        let normalized = ((frequency_to_semitone(*hz) - min_semitone) / range).clamp(0.0, 1.0);
        let y = top + (1.0 - normalized) * height;
        window.paint_quad(quad(
            Bounds::new(
                point(
                    px(x - marker_width / 2.0),
                    px((y - marker_height / 2.0).max(top)),
                ),
                size(px(marker_width), px(marker_height)),
            ),
            px(1.0),
            rgba((color << 8) | 0xdd),
            px(0.0),
            transparent_black(),
            Default::default(),
        ));
    }
}

fn pitch_legend(theme: Theme, label: &'static str, color: u32) -> AnyElement {
    ui::pitch_legend(theme, label, color)
}

fn lyric_bounds(lyrics: &[LyricSegment], song_title: Option<&str>) -> Option<(u64, u64)> {
    let first = lyrics
        .iter()
        .find(|segment| !is_lyric_metadata(segment, song_title))?;
    let last = lyrics
        .iter()
        .rev()
        .find(|segment| !is_lyric_metadata(segment, song_title))?;
    Some((first.start_ms as u64, last.end_ms as u64))
}

/// Whether a timed line is file metadata rather than something the singer
/// performs: the "Title - Artist" header, credits and copyright notices.
///
/// LRC files commonly begin with several such lines, each with a real
/// timestamp. Counting them as lyrics made the first lyric start at 0:00, so
/// the skip-intro button (and its seek target) never had an intro to skip.
fn is_lyric_metadata(segment: &LyricSegment, song_title: Option<&str>) -> bool {
    let text = segment.text.trim();
    if text.is_empty() {
        return true;
    }

    // A title header carries a dash ("Title - Artist", "Title-Artist"). A
    // first sung line that happens to equal the title has no dash and is kept.
    if let Some(title) = song_title.map(str::trim).filter(|title| !title.is_empty())
        && text.contains(title)
        && (text.contains(" - ") || text.contains('-') || text.contains('－') || text.contains('—'))
    {
        return true;
    }

    // Credit lines such as "词：…", "编曲/混音：…" or "Lyrics by：…".
    if let Some((prefix, _)) = text.split_once(['：', ':']) {
        let prefix = prefix.trim().to_lowercase();
        if !prefix.is_empty()
            && prefix.chars().count() <= 24
            && LYRIC_CREDIT_MARKERS
                .iter()
                .any(|marker| prefix.contains(marker))
        {
            return true;
        }
    }

    // Section/promo markers and copyright notices some files append.
    text.starts_with('【')
        || text.starts_with('『')
        || text.starts_with('[')
        || text.starts_with("未经")
        || text.contains("不得翻唱")
        || text.contains("著作权")
        || text.contains("版权")
}

#[cfg(test)]
mod tests {
    use super::{
        LYRIC_LINE_HEIGHT, LYRIC_VIEWPORT_HEIGHT, LYRIC_VISIBLE_LINES, is_lyric_metadata,
        lyric_bounds,
    };
    use kba_core::LyricSegment;

    fn lyric(start_ms: u32, end_ms: u32, text: &str) -> LyricSegment {
        LyricSegment {
            text: text.to_string(),
            start_ms,
            end_ms,
            words: Vec::new(),
        }
    }

    #[test]
    fn lyric_viewport_keeps_five_full_rows() {
        assert_eq!(LYRIC_VISIBLE_LINES, 5.0);
        assert_eq!(LYRIC_VIEWPORT_HEIGHT, LYRIC_LINE_HEIGHT * 5.0);
    }

    #[test]
    fn lyric_bounds_skip_title_credits_and_trailing_notice() {
        let lyrics = vec![
            lyric(0, 8_730, "不分手的恋爱 - 汪苏泷"),
            lyric(8_730, 17_470, "词：汪苏泷"),
            lyric(17_470, 26_210, "曲：汪苏泷"),
            lyric(26_210, 29_320, "不知不觉不问 不痛不痒"),
            lyric(183_190, 187_190, "爱永远一样"),
            lyric(187_190, 191_000, "未经许可，不得翻唱或使用"),
        ];

        assert_eq!(
            lyric_bounds(&lyrics, Some("不分手的恋爱")),
            Some((26_210, 187_190))
        );
    }

    #[test]
    fn lyric_bounds_keep_a_first_line_that_equals_the_title() {
        let lyrics = vec![
            lyric(17_920, 22_040, "被伤过的心还可以爱谁"),
            lyric(22_040, 25_730, "没人心疼的滋味"),
        ];

        assert_eq!(
            lyric_bounds(&lyrics, Some("被伤过的心还可以爱谁")),
            Some((17_920, 25_730))
        );
    }

    #[test]
    fn lyric_bounds_skip_english_credits() {
        let lyrics = vec![
            lyric(0, 1_770, "Big Big World - Emilia"),
            lyric(1_770, 3_550, "Lyrics by：Emilia Rydberg"),
            lyric(3_550, 5_320, "Composed by：Lasse Anderson"),
            lyric(5_320, 7_760, "I'm a big big girl"),
        ];

        assert_eq!(
            lyric_bounds(&lyrics, Some("Big Big World")),
            Some((5_320, 7_760))
        );
    }

    #[test]
    fn lyric_bounds_with_only_metadata_have_no_intro_or_outro() {
        let lyrics = vec![
            lyric(0, 4_000, "纯音乐 - 某人"),
            lyric(4_000, 8_000, "作曲：某人"),
        ];

        assert_eq!(lyric_bounds(&lyrics, Some("纯音乐")), None);
    }

    #[test]
    fn a_colon_inside_a_real_lyric_is_kept() {
        assert!(!is_lyric_metadata(&lyric(1_000, 2_000, "我说：走吧"), None));
        assert!(is_lyric_metadata(&lyric(0, 1_000, "制作人：某人"), None));
    }
}
