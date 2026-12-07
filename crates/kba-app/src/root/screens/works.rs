//! Works screen: recordings list, transport, remix and recording actions.

use super::super::*;

use crate::requests::{self, LyricsScope, RequestPayload, Resource};
use crate::task_slot;
use crate::text_input::TextInput;
use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, px, rgb, uniform_list};
use kba_audio::{PlayerSnapshot, PlayerStatus};
use kba_core::{RecordingView, TakeStore};
use kba_ui::button::{ButtonKind, ButtonSpec, ButtonTone};
use kba_ui::theme::Theme;

use std::ops::Range;

use super::super::works_panel::{RemixError, RemixSource, export_file_name};
use super::{
    format_date, format_duration, kit, lyric_gap_caption, score_detail, sing_header_button,
};

impl RootView {
    fn request_works_lyrics(&mut self, song_id: String) {
        if self.works_panel.lyrics_for() == Some(song_id.as_str()) {
            return;
        }
        let Some(ticket) = self.requests.lyrics(LyricsScope::Works, &song_id) else {
            return;
        };

        let requested = song_id.clone();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Lyrics {
                scope: LyricsScope::Works,
                result: kba_bridge::lyrics_for_song(&requested),
                song_id,
            }
        });
    }

    pub(crate) fn open_works_recording(
        &mut self,
        recording: RecordingView,
        cx: &mut Context<Self>,
    ) {
        self.close_overlay(OverlayId::LeaderboardRecordings);
        let focus = recording.id.clone();
        self.toggle_work(recording);
        self.leave_works(cx);
        self.works_panel.set_focus(focus);
        self.works_panel.set_back_to_leaderboard(true);
        cx.notify();
    }

    fn back_to_leaderboard(&mut self, cx: &mut Context<Self>) {
        self.stop_works();
        self.works_panel.set_back_to_leaderboard(false);
        self.go_leaderboard(cx);
    }

    fn toggle_work(&mut self, recording: RecordingView) {
        if self.works_panel.now() == Some(recording.id.as_str()) {
            if self.works_panel.session().player().is_some() {
                if self.works_panel.session().is_playing() {
                    self.works_panel.session_mut().pause();
                } else {
                    self.main.pause();
                    self.works_panel.session_mut().play();
                }
            }
            return;
        }

        self.main.pause();
        let gains = self.audio_prefs.preview_gains();
        if let Err(error) = self.works_panel.session_mut().load_file(
            &recording.wav_path,
            recording.song_id.clone(),
            self.audio_prefs.settings(),
            gains,
            false,
            0,
        ) {
            self.status_line.error(format!("加载作品失败：{error}"));
        }
        self.works_panel.session_mut().play();

        if self.works_panel.lyrics_for() != Some(recording.song_id.as_str()) {
            self.works_panel.clear_lyrics();
        }
        self.request_works_lyrics(recording.song_id.clone());
        self.seek_hover = None;
        self.works_panel.set_now(recording.id);
        self.works_panel.session_mut().clear_snapshot();
    }

    /// Row callbacks capture only the take id; the full record is resolved
    /// from the store on click so virtualised rows never clone it per frame.
    fn toggle_work_by_id(&mut self, id: &str) {
        if let Some(recording) = self.recordings_store.find(id).cloned() {
            self.toggle_work(recording);
        }
    }

    fn start_remix_by_id(&mut self, id: &str) {
        if let Some(recording) = self.recordings_store.find(id).cloned() {
            self.start_remix(recording);
        }
    }

    fn begin_rename_by_id(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(recording) = self.recordings_store.find(id).cloned() {
            self.begin_rename(recording, cx);
        }
    }

    fn export_recording_by_id(&mut self, id: &str) {
        if let Some(recording) = self.recordings_store.find(id).cloned() {
            self.export_recording(recording);
        }
    }

    pub(crate) fn toggle_works_play(&mut self) {
        self.works_panel.session_mut().toggle();
    }

    pub(crate) fn seek_works(&mut self, delta_ms: i64) {
        self.works_panel.session_mut().seek_by(delta_ms);
    }

    pub(crate) fn seek_works_to(&mut self, position_ms: u64) {
        if self.works_panel.session().player().is_none() {
            return;
        }
        let duration = self.works_panel.session().duration_ms();
        if duration == 0 {
            return;
        }
        self.works_panel
            .session_mut()
            .seek(position_ms.min(duration));
    }

    pub(crate) fn open_recordings_dir(&mut self) {
        let dir = kba_bridge::recordings_dir();
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }

    fn begin_rename(&mut self, recording: RecordingView, cx: &mut Context<Self>) {
        let theme = self.theme;
        let input = cx.new(|cx| TextInput::new(cx, &recording.title, "输入新名称", theme));
        self.works_panel.start_rename(recording.id);
        self.works_panel
            .attach_rename_input(input, &mut self.overlays);
        cx.notify();
    }

    pub(crate) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.works_panel.clear_rename(&mut self.overlays);
        cx.notify();
    }

    fn save_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.works_panel.rename_id().map(str::to_string) else {
            return;
        };
        let Some(input) = self.works_panel.rename_input().cloned() else {
            return;
        };
        let title = cx.read_entity(&input, |input, _| input.content().trim().to_string());
        if title.is_empty() {
            self.status_line.error("名称不能为空".to_string());
            return;
        }

        self.works_panel.clear_rename(&mut self.overlays);
        task_slot::spawn(self.events.clone(), move || {
            BackendEvent::RecordingRenamed(
                kba_bridge::rename_recording(&id, &title).map(|()| (id, title)),
            )
        });
        cx.notify();
    }

    fn start_remix(&mut self, recording: RecordingView) {
        let events = self.events.clone();
        task_slot::spawn(events, move || {
            let paths = kba_bridge::audio_paths(&recording.song_id);
            let source = TakeStore::new(kba_bridge::recordings_dir())
                .remix_source(&recording.id)
                .map(|(record, vocal_path)| RemixSource {
                    record,
                    vocal_path,
                    paths,
                })
                .map_err(RemixError::from_take_error);
            BackendEvent::RemixReady { recording, source }
        });
    }

    fn delete_recording(&mut self, id: String) {
        self.works_panel.clear_delete();
        // Release the Windows file lock before the worker removes the WAV;
        // the event handler still stops a stale selection as a fallback.
        if self.works_panel.now() == Some(id.as_str()) {
            self.stop_works();
        }
        task_slot::spawn(self.events.clone(), move || {
            BackendEvent::RecordingDeleted(kba_bridge::delete_recording(&id).map(|_| id))
        });
    }

    fn export_recording(&mut self, recording: RecordingView) {
        let events = self.events.clone();
        std::thread::spawn(move || {
            let default_name = export_file_name(&recording.title);
            let Some(target) = rfd::FileDialog::new()
                .set_title("导出作品")
                .set_file_name(default_name)
                .save_file()
            else {
                return;
            };
            // The save dialog already confirmed an overwrite; keep the old
            // unconditional-replace behaviour by asking the store to overwrite.
            let result = kba_bridge::export_recording(&recording.id, &target, true)
                .map(|()| target.display().to_string());
            let _ = events.send(BackendEvent::RecordingExported(result));
        });
    }

    pub(crate) fn stop_works(&mut self) {
        self.works_panel.session_mut().release();
        // Keep the row selection cleared: a click would otherwise call play()
        // on the released sink and stay silent until load_file runs again.
        self.works_panel.clear_now();
        self.seek_hover = None;
    }

    pub(crate) fn render_remix(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(work) = self.works_panel.remix_work() else {
            return div().flex_1().into_any_element();
        };
        let has_pending = self.main.snapshot().take.pending.is_some();
        let score = if work.max_points > 0 {
            format!("原曲得分 {}", score_detail(work.points, work.max_points))
        } else {
            "原曲得分 未评分".to_string()
        };
        let subtitle = format!(
            "{} · 重新混音 · {}",
            if work.artist.is_empty() {
                "未知歌手"
            } else {
                &work.artist
            },
            score
        );

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(32.0))
            .py(px(16.0))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .child(work.title.clone()),
                    )
                    .child(div().text_sm().text_color(rgb(theme.muted)).child(subtitle)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(sing_header_button(
                        "remix-menu-button",
                        theme,
                        "⋯",
                        cx,
                        |view, cx| {
                            view.toggle_overlay(OverlayId::SingMenu);
                            cx.notify();
                        },
                    ))
                    .child(button(
                        theme,
                        ButtonSpec::label("remix-back", ButtonKind::Action, "返回作品"),
                        cx,
                        |view, cx| view.go_works(cx),
                    )),
            );

        if !has_pending {
            let text = if self.main.snapshot().transport.status == PlayerStatus::Loading {
                "正在加载伴奏和干声…"
            } else if self.main.snapshot().take.last.is_some() {
                "重混已保存，可返回作品列表查看。"
            } else {
                "没有待保存的重混结果，返回作品列表即可。"
            };
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .bg(rgb(theme.background))
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(14.0))
                        .px(px(48.0))
                        .child(div().text_sm().text_color(rgb(theme.muted)).child(text))
                        .when(self.main.snapshot().take.error.is_some(), |this| {
                            this.child(
                                div().text_xs().text_color(rgb(theme.danger)).child(
                                    self.main
                                        .snapshot()
                                        .take
                                        .error
                                        .as_ref()
                                        .map(|error| error.to_string())
                                        .unwrap_or_default(),
                                ),
                            )
                        })
                        .child(button(
                            theme,
                            ButtonSpec::label("remix-done-back", ButtonKind::Action, "返回作品")
                                .primary(),
                            cx,
                            |view, cx| view.go_works(cx),
                        )),
                )
                .into_any_element();
        }

        let position_ms = self.main.snapshot().transport.position_ms;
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
        let gap_caption = lyric_gap_caption(
            self.sing_stage.lyrics(),
            position_ms.min(u32::MAX as u64) as u32,
        );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .bg(rgb(theme.background))
            .child(header)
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
                    .child(self.render_review_panel(true, cx)),
            )
            .into_any_element()
    }

    pub(crate) fn render_works(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let card_open = self.works_panel.now().is_some();

        if self.works_panel.rename_focus_pending()
            && let Some(input) = self.works_panel.rename_input()
        {
            let handle = cx.read_entity(input, |input, cx| input.focus_handle(cx));
            window.focus(&handle);
            self.works_panel.clear_rename_focus();
        }
        let total = self.recordings_store.len();
        // The player card is a floating overlay: it must not shrink the list
        // viewport (which changed how many rows were visible). Instead add
        // blank spacer rows at the end so the last work can scroll above it.
        let spacer_rows = if card_open {
            (WORKS_CARD_HEIGHT / WORKS_ROW_HEIGHT).ceil() as usize
        } else {
            0
        };
        let item_count = total + spacer_rows;
        // Focus-first ordering is expressed as an index mapping instead of a
        // sorted Vec of cloned rows: one O(n) lookup per frame, no per-row copy.
        let focus_index = self.works_panel.focus().and_then(|focus| {
            self.recordings_store
                .all()
                .iter()
                .position(|r| r.id == focus)
        });
        let list = if total == 0 {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_1()
                .gap(px(10.0))
                .child(div().text_lg().text_color(rgb(theme.muted)).child(
                    if self.requests.is_loading(Resource::Recordings) {
                        "正在读取作品…"
                    } else {
                        "还没有保存的作品"
                    },
                ))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(theme.muted))
                        .child("唱完点“保存录音”，作品会出现在这里。"),
                )
                .into_any_element()
        } else {
            uniform_list(
                "works-list",
                item_count,
                cx.processor(
                    move |view: &mut RootView, range: Range<usize>, _window, cx| {
                        let all = view.recordings_store.all();
                        let total = all.len();
                        let works_now = view.works_panel.now();
                        let works_state = view.works_panel.session().snapshot();
                        let confirm_delete = view.works_panel.confirm_delete();
                        range
                            .filter_map(|row_index| {
                                if row_index >= total {
                                    // Blank spacer so the last work can scroll
                                    // above the floating player card.
                                    return Some(works_row_frame(
                                        div().h_full().into_any_element(),
                                    ));
                                }
                                let store_index =
                                    focus_first_store_index(row_index, total, focus_index)?;
                                Some(works_row_frame(works_row(
                                    view.theme,
                                    &all[store_index],
                                    works_now,
                                    works_state,
                                    confirm_delete,
                                    cx,
                                )))
                            })
                            .collect::<Vec<_>>()
                    },
                ),
            )
            .flex_1()
            .min_h(px(0.0))
            .px(px(16.0))
            .track_scroll(self.works_panel.list_scroll())
            .into_any_element()
        };

        let list_area = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .child(list)
            .child(self.render_list_scrollbar(self.works_panel.list_scroll_handle(), cx));

        let mut page = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(18.0))
            .p(px(32.0))
            .bg(rgb(theme.background))
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child("作品"))
                            .child(
                                div().text_sm().text_color(rgb(theme.muted)).child(format!(
                                    "{} 个已保存的演唱",
                                    self.recordings_store.len()
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(self.works_panel.back_to_leaderboard(), |this| {
                                this.child(button(
                                    theme,
                                    ButtonSpec::label(
                                        "works-back-leaderboard",
                                        ButtonKind::Action,
                                        "返回排行榜",
                                    ),
                                    cx,
                                    |view, cx| view.back_to_leaderboard(cx),
                                ))
                            })
                            .child(button(
                                theme,
                                ButtonSpec::label("works-folder", ButtonKind::Action, "打开文件夹"),
                                cx,
                                |view, _| view.open_recordings_dir(),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label(
                                    "works-refresh",
                                    ButtonKind::Action,
                                    if self.requests.is_loading(Resource::Recordings) {
                                        "刷新中…"
                                    } else {
                                        "刷新"
                                    },
                                )
                                .enabled(!self.requests.is_loading(Resource::Recordings)),
                                cx,
                                |view, _| view.request_recordings(),
                            )),
                    ),
            );

        page = page.child(list_area);

        page.into_any_element()
    }

    pub(crate) fn render_works_transport(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(now) = self.works_panel.now() else {
            return div().into_any_element();
        };
        let Some(recording) = self.recordings_store.find(now) else {
            return div().into_any_element();
        };
        let state = self.works_panel.session().snapshot();
        let capable = state.transport.status == PlayerStatus::Ready;
        let artist = if recording.artist.is_empty() {
            "未知歌手"
        } else {
            &recording.artist
        };
        let subtitle = artist.to_string();
        let cover = self
            .catalog
            .song(&recording.song_id)
            .and_then(|song| song.album_art.as_deref())
            .filter(|path| !path.is_empty());
        let lyric_position = recording
            .start_ms
            .saturating_add(state.transport.position_ms)
            .min(u32::MAX as u64) as u32;
        let status = match state.transport.status {
            PlayerStatus::Idle => "准备中".to_string(),
            PlayerStatus::Loading => "正在加载…".to_string(),
            PlayerStatus::Ready if state.transport.playing => "正在播放".to_string(),
            PlayerStatus::Ready if state.transport.position_ms > 0 => "已暂停".to_string(),
            PlayerStatus::Ready => "已就绪".to_string(),
            PlayerStatus::Error => state
                .transport
                .error
                .clone()
                .map(|error| format!("播放出错：{error}"))
                .unwrap_or_else(|| "播放出错".to_string()),
        };

        self.render_player_card(
            PlayerCard {
                target: PlaybackTarget::Works,
                title: &recording.title,
                subtitle,
                cover,
                position_ms: state.transport.position_ms,
                duration_ms: state.transport.duration_ms,
                playing: state.transport.playing,
                ready: capable,
                lyrics: self.works_panel.lyrics(),
                lyrics_position_ms: lyric_position,
                lyrics_loading: self.requests.is_loading(Resource::WorksLyrics),
                status,
            },
            cx,
        )
    }

    pub(crate) fn render_recording_rename_overlay(&self, cx: &Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(input) = self.works_panel.rename_input() else {
            return div().into_any_element();
        };

        kit::modal_scrim(
            div()
                .occlude()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .w(px(420.0))
                .max_w(px(520.0))
                .p(px(22.0))
                .rounded(px(14.0))
                .bg(rgb(theme.surface))
                .border_1()
                .border_color(rgb(theme.accent))
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .child("重命名作品"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .child("输入新的作品名称，保存后会写回作品信息。"),
                )
                .child(input.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(button(
                            theme,
                            ButtonSpec::label(
                                "rename-recording-overlay-save",
                                ButtonKind::Action,
                                "保存名称",
                            )
                            .primary(),
                            cx,
                            |view, cx| view.save_rename(cx),
                        ))
                        .child(button(
                            theme,
                            ButtonSpec::label(
                                "rename-recording-overlay-cancel",
                                ButtonKind::Action,
                                "取消",
                            ),
                            cx,
                            |view, cx| view.cancel_rename(cx),
                        )),
                )
                .into_any_element(),
        )
    }
}
/// A works list row measures the same height for `uniform_list`; the 6px gap
/// between rows lives inside the wrapper.
const WORKS_ROW_HEIGHT: f32 = 74.0;
/// Bottom inset reserved for the floating player card (card height plus its
/// 12px offset). It must match the card, not add an extra row, or the list
/// shows a large blank band above the card.
const WORKS_CARD_HEIGHT: f32 = 160.0;
const WORKS_ROW_GAP: f32 = 6.0;

fn works_row_frame(row: AnyElement) -> AnyElement {
    div()
        .h(px(WORKS_ROW_HEIGHT))
        .pb(px(WORKS_ROW_GAP))
        .child(row)
        .into_any_element()
}

/// Maps a virtualised row to its index in the store with the focused take
/// pinned first. `focus_index` is the focused take's store position.
fn focus_first_store_index(
    row_index: usize,
    total: usize,
    focus_index: Option<usize>,
) -> Option<usize> {
    let index = match focus_index.filter(|&focus| focus < total) {
        None => row_index,
        Some(focus) if row_index == 0 => focus,
        Some(focus) => {
            let before = row_index - 1;
            if before >= focus { before + 1 } else { before }
        }
    };
    (index < total).then_some(index)
}

fn works_row(
    theme: Theme,
    recording: &RecordingView,
    works_now: Option<&str>,
    works_state: &PlayerSnapshot,
    confirm_delete: Option<&str>,
    cx: &Context<RootView>,
) -> AnyElement {
    let id = recording.id.as_str();
    let current = works_now == Some(id);
    let playing = current && works_state.transport.playing;
    let button_label = if playing { "暂停" } else { "播放" };
    let artist = if recording.artist.is_empty() {
        "未知歌手"
    } else {
        &recording.artist
    };
    let score_text = if recording.max_points > 0 {
        format!(
            "得分 {}",
            score_detail(recording.points, recording.max_points)
        )
    } else {
        "得分 未评分".to_string()
    };
    // Callbacks capture only the take id; the full record is looked up from
    // the store on click, so a frame builds no RecordingView clones.
    let play_id = recording.id.clone();
    let remix_id = recording.id.clone();
    let rename_id = recording.id.clone();
    let export_id = recording.id.clone();
    let delete_id = recording.id.clone();
    let button_id = SharedString::from(format!("work-{id}"));
    let confirming = confirm_delete == Some(id);

    let actions = if confirming {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("work-delete-yes-{id}")),
                    ButtonKind::Action,
                    "确认删除",
                )
                .primary(),
                cx,
                move |view, _| view.delete_recording(delete_id.clone()),
            ))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("work-delete-no-{id}")),
                    ButtonKind::Action,
                    "取消",
                ),
                cx,
                move |view, cx| {
                    view.works_panel.clear_delete();
                    cx.notify();
                },
            ))
    } else {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(button(
                theme,
                ButtonSpec::label(button_id, ButtonKind::Action, button_label).tone(if current {
                    ButtonTone::Primary
                } else {
                    ButtonTone::Neutral
                }),
                cx,
                move |view, _| view.toggle_work_by_id(&play_id),
            ))
            .when(recording.vocal_path.is_some(), |this| {
                this.child(button(
                    theme,
                    ButtonSpec::label(
                        SharedString::from(format!("work-remix-{id}")),
                        ButtonKind::Action,
                        "重混",
                    ),
                    cx,
                    move |view, _| view.start_remix_by_id(&remix_id),
                ))
            })
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("work-rename-{id}")),
                    ButtonKind::Action,
                    "重命名",
                ),
                cx,
                move |view, cx| view.begin_rename_by_id(&rename_id, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("work-export-{id}")),
                    ButtonKind::Action,
                    "导出",
                ),
                cx,
                move |view, _| view.export_recording_by_id(&export_id),
            ))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("work-delete-{id}")),
                    ButtonKind::Action,
                    "删除",
                ),
                cx,
                move |view, cx| {
                    view.works_panel.arm_delete(delete_id.clone());
                    cx.notify();
                },
            ))
    };

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .h(px(WORKS_ROW_HEIGHT - WORKS_ROW_GAP))
        .px(px(18.0))
        .py(px(14.0))
        .rounded(px(8.0))
        .bg(rgb(if current {
            theme.surface_raised
        } else {
            theme.surface
        }))
        .border_1()
        .border_color(rgb(if current { theme.accent } else { theme.surface }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_sm().child(recording.title.clone()))
                .child(div().text_xs().text_color(rgb(theme.muted)).child(format!(
                    "{} · {} · {} · {}",
                    artist,
                    score_text,
                    format_duration(recording.duration_ms),
                    format_date(recording.created_unix_ms)
                ))),
        )
        .child(actions)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::focus_first_store_index;

    fn order(total: usize, focus_index: Option<usize>) -> Vec<usize> {
        (0..total)
            .filter_map(|row_index| focus_first_store_index(row_index, total, focus_index))
            .collect()
    }

    #[test]
    fn rows_without_focus_keep_store_order() {
        assert_eq!(order(4, None), vec![0, 1, 2, 3]);
    }

    #[test]
    fn focus_is_pinned_to_the_first_row() {
        assert_eq!(order(5, Some(0)), vec![0, 1, 2, 3, 4]);
        assert_eq!(order(5, Some(2)), vec![2, 0, 1, 3, 4]);
        assert_eq!(order(5, Some(4)), vec![4, 0, 1, 2, 3]);
    }

    #[test]
    fn rows_outside_the_store_are_dropped() {
        assert_eq!(focus_first_store_index(4, 4, None), None);
        assert_eq!(focus_first_store_index(5, 4, Some(2)), None);
        assert_eq!(focus_first_store_index(0, 0, None), None);
    }

    #[test]
    fn stale_focus_index_falls_back_to_store_order() {
        // The caller passes None when the focused id is gone; an out-of-range
        // index is handled the same way defensively.
        assert_eq!(order(3, Some(3)), vec![0, 1, 2]);
        assert_eq!(order(3, Some(99)), vec![0, 1, 2]);
    }
}
