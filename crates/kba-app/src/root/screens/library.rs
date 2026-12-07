//! Library screen: browsing, searching, playlists, queue and song menus.

use super::super::*;

use super::super::catalog::LibraryRow;
use super::super::library_browser::{LibraryTab, PlaylistDelete, QueueSongNext};
use super::{
    SongRowMode, display_artist, kit, library_row_frame, library_song_row, song_table_header,
};

use std::ffi::OsString;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::play_queue::EndAction;
use crate::requests::{self, RequestPayload, Resource};
use crate::task_slot;
use crate::text_input::TextInput;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, MouseButton, Render, ScrollHandle, SharedString, Window, div,
    px, rgb, uniform_list,
};
use kba_audio::{Player, PlayerStatus};
use kba_core::{AnalyzerState, PlaylistView, SongStatus};
use kba_ui::button::{ButtonKind, ButtonSpec, ButtonTone};
use kba_ui::theme::Theme;

/// A floating preview shown while a queue row is dragged.
struct QueueDragPreview {
    position: gpui::Point<gpui::Pixels>,
    index: usize,
    title: String,
    artist: String,
    current: bool,
    theme: Theme,
}

impl Render for QueueDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let accent = if self.current {
            theme.accent
        } else {
            theme.text
        };
        let muted = theme.muted;
        let row_background = if self.current {
            theme.surface
        } else {
            theme.surface_raised
        };
        let row_border = if self.current {
            theme.accent
        } else {
            theme.surface_raised
        };

        div()
            .pl(px((f32::from(self.position.x) - 178.0).max(0.0)))
            .pt(px((f32::from(self.position.y) - 20.0).max(0.0)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .w(px(356.0))
                    .p(px(6.0))
                    .rounded(px(6.0))
                    .bg(rgb(row_background))
                    .border_1()
                    .border_color(rgb(row_border))
                    .child(
                        div()
                            .w(px(20.0))
                            .text_xs()
                            .text_color(rgb(accent))
                            .child((self.index + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(accent))
                                    .truncate()
                                    .child(self.title.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(muted))
                                    .truncate()
                                    .child(self.artist.clone()),
                            ),
                    )
                    .child(div().text_xs().text_color(rgb(muted)).child("▶"))
                    .child(div().text_xs().text_color(rgb(muted)).child("✕")),
            )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SongMenu {
    song_id: String,
    x: f32,
    y: f32,
    playlist_open: bool,
}

const SONG_MENU_ITEM_HEIGHT: f32 = 33.0;
const QUEUE_ROW_HEIGHT: f32 = 48.0;
impl RootView {
    fn pick_folder(&mut self) {
        if self.browser.picking_folder {
            return;
        }
        self.browser.picking_folder = true;

        task_slot::spawn(self.events.clone(), move || {
            let path = rfd::FileDialog::new()
                .set_title("选择音乐文件夹")
                .pick_folder();
            BackendEvent::FolderPicked(path)
        });
    }

    pub(crate) fn play_song(&mut self, id: String, cx: &mut Context<Self>) {
        let navigate = self.screen != Screen::Library;
        self.start_playback(id, navigate, cx);
    }

    fn start_library_playback(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(song) = self.catalog.song(&id).cloned() else {
            return;
        };
        if song.path.is_empty() {
            self.status_line
                .error("这首歌没有可播放的音频文件。".to_string());
            cx.notify();
            return;
        }

        self.close_overlay(OverlayId::SongMenu);
        self.browser.queue.set_current_to_id(&id);
        if let Some(player) = self.works_panel.session().player() {
            player.pause();
        }
        if self.catalog.selected_id() != Some(id.as_str()) {
            self.select_song(id.clone(), cx);
        }
        self.browser.library_card_open = true;
        self.browser.library_playback_song = Some(id.clone());
        self.request_library_lyrics(id.clone());
        self.seek_hover = None;
        let previous_serial = self.main.player().map(Player::load_serial).unwrap_or(0);

        let gains = self.audio_prefs.preview_gains();
        let result =
            self.main
                .load_file(&song.path, id, self.audio_prefs.settings(), gains, false, 0);
        if let Err(error) = result {
            self.browser.library_card_open = false;
            self.browser.library_playback_song = None;
            self.status_line.error(format!("加载歌曲失败：{error}"));
            cx.notify();
            return;
        }

        self.main.set_preview(true);
        self.main.clear_snapshot();
        self.playback_flow.arm_autoplay(previous_serial);
        self.status_line.clear();
        cx.notify();
    }

    fn start_playback(&mut self, id: String, navigate: bool, cx: &mut Context<Self>) {
        if !navigate && self.screen == Screen::Library {
            self.start_library_playback(id, cx);
            return;
        }

        let Some(song) = self.catalog.song(&id) else {
            return;
        };
        if song.status != SongStatus::Ready {
            self.status_line
                .error("这首歌还没有分析完成，分析后才能播放。".to_string());
            cx.notify();
            return;
        }

        self.close_overlay(OverlayId::SongMenu);
        let previous_serial = self.main.player().map(Player::load_serial).unwrap_or(0);
        if self.catalog.selected_id() != Some(id.as_str()) {
            self.select_song(id.clone(), cx);
        }
        if navigate || self.screen == Screen::Sing {
            self.go_sing(cx);
        }
        self.playback_flow.arm_autoplay(previous_serial);
        self.status_line.clear();
        cx.notify();
    }

    fn toggle_queue(&mut self, cx: &mut Context<Self>) {
        self.browser.toggle_queue(&mut self.overlays);
        cx.notify();
    }

    fn remove_queue_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.browser.remove_queue_item(index) {
            return;
        }
        cx.notify();
    }

    fn clear_queue(&mut self, cx: &mut Context<Self>) {
        self.browser.clear_queue();
        cx.notify();
    }

    fn move_queue_item_to(&mut self, source: usize, target: usize, cx: &mut Context<Self>) {
        if !self.browser.move_queue_item_to(source, target) {
            return;
        }
        cx.notify();
    }

    fn play_queue_item(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(id) = self.browser.queue.select(index) else {
            return;
        };
        self.start_library_playback(id, cx);
        cx.notify();
    }

    fn toggle_queue_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.browser.queue.index() == Some(index)
            && (self.main.snapshot().transport.playing
                || (self.main.snapshot().transport.status == PlayerStatus::Ready
                    && self.main.snapshot().transport.position_ms > 0))
        {
            self.toggle_library_playback();
        } else {
            self.play_queue_item(index, cx);
        }
    }

    fn queue_song_next(&mut self, id: String, cx: &mut Context<Self>) {
        match self
            .browser
            .queue_song_next(&id, &self.catalog, &mut self.overlays)
        {
            QueueSongNext::Missing => return,
            QueueSongNext::NoPath => {
                self.status_line
                    .error("这首歌没有可播放的音频文件。".to_string());
            }
            QueueSongNext::AlreadyQueued(title) => {
                self.status_line.info(format!("已在播放列表：{title}"));
            }
            QueueSongNext::Added(title) => {
                self.status_line.info(format!("已添加到播放列表：{title}"));
            }
        }
        cx.notify();
    }

    fn analyze_song(&mut self, id: String, cx: &mut Context<Self>) {
        if self.browser.enqueuing {
            self.status_line
                .info("已有歌曲正在加入分析队列…".to_string());
            cx.notify();
            return;
        }
        let Some(song) = self.catalog.song(&id) else {
            return;
        };
        if matches!(song.status, SongStatus::Queued | SongStatus::Analyzing) {
            self.status_line
                .info("这首歌已经在分析队列中。".to_string());
            cx.notify();
            return;
        }

        let title = song.title.clone();
        self.close_overlay(OverlayId::SongMenu);
        self.browser.enqueuing = true;
        self.status_line.info(format!("已加入分析队列：{title}"));
        task_slot::spawn(self.events.clone(), move || {
            BackendEvent::Enqueued(kba_bridge::enqueue_song(&id))
        });
        cx.notify();
    }

    fn reveal_song(&mut self, id: String) {
        self.close_overlay(OverlayId::SongMenu);
        let Some(song) = self.catalog.song(&id) else {
            return;
        };
        if song.path.is_empty() {
            return;
        }

        // Explorer splits `/select,<path>` at commas unless only the path is
        // quoted. `Command::arg` would quote the whole argument ("/select,...")
        // and make Explorer open the wrong folder, so pass the quoted path
        // through verbatim with `raw_arg`.
        let path = PathBuf::from(&song.path);
        let mut quoted = OsString::from("\"");
        quoted.push(&path);
        quoted.push("\"");
        let _ = std::process::Command::new("explorer.exe")
            .arg("/select,")
            .raw_arg(quoted)
            .spawn();
    }

    pub(crate) fn open_song_menu(&mut self, id: String, x: f32, y: f32, cx: &mut Context<Self>) {
        self.browser.song_menu = Some(SongMenu {
            song_id: id,
            x,
            y,
            playlist_open: false,
        });
        self.open_overlay(OverlayId::SongMenu);
        cx.notify();
    }

    pub(crate) fn cycle_loop_mode(&mut self, cx: &mut Context<Self>) {
        let mode = self.browser.queue.cycle_loop_mode();
        self.status_line.info(format!("循环模式：{}", mode.label()));
        cx.notify();
    }

    fn replay_current(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(player) = self.main.player() else {
            return false;
        };
        player.seek(0);
        player.play();
        self.sing_stage.clear_graph();
        cx.notify();
        true
    }

    fn play_shuffled_next(&mut self, cx: &mut Context<Self>) -> bool {
        if !(self.main.is_preview() || self.screen == Screen::Library) {
            return false;
        }

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as usize + duration.subsec_nanos() as usize)
            .unwrap_or(0);
        let Some((_, id)) = self.browser.queue.shuffle_next(seed) else {
            return false;
        };

        self.start_library_playback(id, cx);
        true
    }

    pub(crate) fn handle_track_ended(&mut self, cx: &mut Context<Self>) -> bool {
        let allow_queue_navigation = self.main.is_preview() || self.screen == Screen::Library;
        match self.browser.queue.end_action(allow_queue_navigation) {
            EndAction::Stop => false,
            EndAction::Replay => self.replay_current(cx),
            EndAction::PlayNext => self.play_next_queued(cx),
            EndAction::Shuffle => {
                if self.play_shuffled_next(cx) {
                    true
                } else {
                    self.play_next_queued(cx)
                }
            }
            EndAction::RestartList => {
                let Some((_, id)) = self.browser.queue.restart() else {
                    return false;
                };
                self.start_library_playback(id, cx);
                true
            }
        }
    }

    pub(crate) fn can_play_queue_previous(&self) -> bool {
        self.browser.queue.can_previous()
    }

    pub(crate) fn can_play_queue_next(&self) -> bool {
        self.browser.queue.can_next()
    }

    fn play_next_queued(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((_, id)) = self.browser.queue.next() else {
            return false;
        };
        self.start_library_playback(id, cx);
        true
    }

    pub(crate) fn play_library_previous(&mut self, cx: &mut Context<Self>) {
        let Some((_, id)) = self.browser.queue.previous() else {
            return;
        };
        self.start_library_playback(id, cx);
    }

    pub(crate) fn play_library_next(&mut self, cx: &mut Context<Self>) {
        self.play_next_queued(cx);
    }

    fn begin_create_playlist(&mut self, cx: &mut Context<Self>) {
        let theme = self.theme;
        self.browser.begin_create_playlist(&mut self.overlays);
        self.browser.playlist_input =
            Some(cx.new(|cx| TextInput::new(cx, "", "播放列表名称", theme)));
        cx.notify();
    }

    fn cancel_create_playlist(&mut self, cx: &mut Context<Self>) {
        self.browser.cancel_create_playlist();
        cx.notify();
    }

    fn save_new_playlist(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.browser.playlist_input.as_ref() else {
            return;
        };
        let name = cx.read_entity(input, |input, _| input.content().trim().to_string());
        if name.is_empty() {
            self.status_line.error("播放列表名称不能为空".to_string());
            return;
        }

        self.browser.commit_new_playlist();
        let ticket = self.requests.playlists_mutation();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Playlists(
                kba_bridge::create_playlist(&name).and_then(|_| kba_bridge::playlists()),
            )
        });
        cx.notify();
    }

    fn begin_rename_playlist(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.browser.selected_playlist.clone() else {
            return;
        };
        let Some(name) = self
            .catalog
            .playlists()
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| playlist.name.clone())
        else {
            return;
        };
        let theme = self.theme;
        self.browser.begin_rename_playlist(id);
        self.browser.rename_playlist_input =
            Some(cx.new(|cx| TextInput::new(cx, &name, "输入新的歌单名称", theme)));
        self.open_overlay(OverlayId::PlaylistRename);
        cx.notify();
    }

    pub(crate) fn cancel_rename_playlist(&mut self, cx: &mut Context<Self>) {
        self.browser.cancel_rename_playlist(&mut self.overlays);
        cx.notify();
    }

    fn save_rename_playlist(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.browser.rename_playlist_id.clone() else {
            return;
        };
        let Some(input) = self.browser.rename_playlist_input.as_ref() else {
            return;
        };
        let name = cx.read_entity(input, |input, _| input.content().trim().to_string());
        if name.is_empty() {
            self.status_line.error("歌单名称不能为空".to_string());
            cx.notify();
            return;
        }
        if name.chars().count() > 80 {
            self.status_line
                .error("歌单名称不能超过 80 个字符".to_string());
            cx.notify();
            return;
        }

        self.browser.commit_rename_playlist(&mut self.overlays);
        let ticket = self.requests.playlists_mutation();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Playlists(
                kba_bridge::rename_playlist(&id, &name).and_then(|()| kba_bridge::playlists()),
            )
        });
        cx.notify();
    }

    fn select_playlist(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.browser
            .select_playlist(id, &mut self.catalog, &mut self.overlays);
        cx.notify();
    }

    fn delete_selected_playlist(&mut self, cx: &mut Context<Self>) {
        match self
            .browser
            .delete_selected_playlist(&mut self.catalog, &mut self.overlays)
        {
            PlaylistDelete::Missing => return,
            PlaylistDelete::Armed => {}
            PlaylistDelete::Confirmed(id) => {
                let ticket = self.requests.playlists_mutation();
                requests::spawn(self.events.clone(), ticket, move || {
                    RequestPayload::Playlists(
                        kba_bridge::delete_playlist(&id).and_then(|()| kba_bridge::playlists()),
                    )
                });
            }
        }
        cx.notify();
    }

    fn add_song_to_playlist(
        &mut self,
        playlist_id: String,
        song_id: String,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.requests.playlists_mutation();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Playlists(
                kba_bridge::add_song_to_playlist(&playlist_id, &song_id)
                    .and_then(|()| kba_bridge::playlists()),
            )
        });
        self.status_line.info("已加入歌单".to_string());
        cx.notify();
    }

    fn remove_song_from_current_playlist(&mut self, song_id: String, cx: &mut Context<Self>) {
        let Some(playlist_id) = self.browser.selected_playlist.clone() else {
            return;
        };
        let ticket = self.requests.playlists_mutation();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Playlists(
                kba_bridge::remove_song_from_playlist(&playlist_id, &song_id)
                    .and_then(|()| kba_bridge::playlists()),
            )
        });
        self.status_line.info("已从歌单移除".to_string());
        cx.notify();
    }

    fn play_selected_playlist(&mut self, cx: &mut Context<Self>) {
        let Some((playlist_name, playlist_song_ids)) = self
            .browser
            .selected_playlist
            .as_deref()
            .and_then(|id| {
                self.catalog
                    .playlists()
                    .iter()
                    .find(|playlist| playlist.id == id)
            })
            .map(|playlist| (playlist.name.clone(), playlist.song_ids.clone()))
        else {
            return;
        };
        let ids: Vec<String> = playlist_song_ids
            .into_iter()
            .filter(|id| {
                self.catalog
                    .song(id)
                    .is_some_and(|song| !song.path.is_empty())
            })
            .collect();
        let Some(first) = ids.first().cloned() else {
            self.status_line
                .error("这个播放列表还没有可播放的歌曲".to_string());
            cx.notify();
            return;
        };

        self.browser.queue.load(ids);
        self.play_song(first, cx);
        self.status_line
            .info(format!("正在播放歌单：{playlist_name}"));
        cx.notify();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.browser.search_input.as_ref() {
            cx.update_entity(input, |input, cx| input.clear(cx));
        }
        self.browser.clear_search(&mut self.catalog);
        cx.notify();
    }

    pub(crate) fn toggle_library_playback(&mut self) {
        self.main.toggle();
    }

    pub(crate) fn close_library_player(&mut self) {
        self.main.stop();
        self.browser.close_player_card();
        self.playback_flow.cancel_autoplay();
        self.seek_hover = None;
    }

    pub(crate) fn render_library(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_1()
            .overflow_hidden()
            .child(self.render_library_sidebar(cx))
            .child(self.render_library_page(window, cx))
            .into_any_element()
    }

    fn render_library_transport(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.browser.library_playback_song.as_deref() else {
            return div().into_any_element();
        };
        let Some(song) = self.catalog.song(id) else {
            return div().into_any_element();
        };
        let loaded = self.main.song_id() == Some(id);
        let state = self.main.snapshot();
        let position_ms = if loaded {
            state.transport.position_ms
        } else {
            0
        };
        let duration_ms = if loaded {
            state.transport.duration_ms
        } else {
            0
        };
        let playing = loaded && state.transport.playing;
        let ready = loaded && state.transport.status == PlayerStatus::Ready;
        let subtitle = display_artist(song);
        let cover = song.album_art.as_deref().filter(|path| !path.is_empty());
        let lyric_position = position_ms.min(u32::MAX as u64) as u32;
        let status = if !loaded {
            "正在加载…".to_string()
        } else {
            match state.transport.status {
                PlayerStatus::Idle => "准备中".to_string(),
                PlayerStatus::Loading => "正在加载…".to_string(),
                PlayerStatus::Ready if playing => "正在播放".to_string(),
                PlayerStatus::Ready if position_ms > 0 => "已暂停".to_string(),
                PlayerStatus::Ready => "已就绪".to_string(),
                PlayerStatus::Error => state
                    .transport
                    .error
                    .clone()
                    .map(|error| format!("播放出错：{error}"))
                    .unwrap_or_else(|| "播放出错".to_string()),
            }
        };

        self.render_player_card(
            PlayerCard {
                target: PlaybackTarget::Library,
                title: &song.title,
                subtitle,
                cover,
                position_ms,
                duration_ms,
                playing,
                ready,
                lyrics: &self.browser.library_lyrics,
                lyrics_position_ms: lyric_position,
                lyrics_loading: self.requests.is_loading(Resource::LibraryLyrics),
                status,
            },
            cx,
        )
    }

    fn render_library_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        if !self.browser.library_sidebar_open {
            return div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .w(px(48.0))
                .h_full()
                .bg(rgb(theme.surface))
                .border_r_1()
                .border_color(rgb(theme.border))
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .pt(px(18.0))
                        .pb(px(12.0))
                        .child(button(
                            theme,
                            ButtonSpec::label("sidebar-expand", ButtonKind::Icon, ">"),
                            cx,
                            |view, cx| view.toggle_library_sidebar(cx),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .child("曲库"),
                )
                .child(div().flex_1())
                .into_any_element();
        }

        let library = self.catalog.library();
        let scanning = library.total > library.processed;
        let folders = library.folders.clone();
        let has_folders = !folders.is_empty();
        let count_label = if scanning {
            format!("扫描中 {}/{}", library.processed, library.total)
        } else {
            format!("{} 首", library.songs.len())
        };
        let count_color = if scanning { theme.accent } else { theme.muted };

        let folder_rows = folders
            .into_iter()
            .map(|folder| {
                let remove_path = PathBuf::from(&folder.path);
                let remove_id = SharedString::from(format!("remove-folder-{}", folder.path));
                div()
                    .id(SharedString::from(format!("folder-{}", folder.path)))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(|this| this.bg(rgb(theme.surface_raised)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(theme.text))
                            .child(folder.path),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .bg(rgb(theme.surface_raised))
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child(format!("{} 首", folder.count)),
                    )
                    .child(button(
                        theme,
                        ButtonSpec::label(remove_id, ButtonKind::Icon, "✕")
                            .enabled(!self.browser.scanning_request),
                        cx,
                        move |view, cx| {
                            view.remove_library_folder(remove_path.clone());
                            cx.notify();
                        },
                    ))
            })
            .collect::<Vec<_>>();

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(240.0))
            .h_full()
            .bg(rgb(theme.surface))
            .border_r_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(20.0))
                    .pt(px(22.0))
                    .pb(px(14.0))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("音乐库"),
                    )
                    .child(button(
                        theme,
                        ButtonSpec::label("sidebar-collapse", ButtonKind::Icon, "<"),
                        cx,
                        |view, cx| view.toggle_library_sidebar(cx),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .px(px(8.0))
                    .child(library_source_item(
                        "library-local",
                        theme,
                        "本地曲库",
                        true,
                        cx,
                        |view, cx| {
                            view.set_library_tab(LibraryTab::All, cx);
                            view.go_library(cx);
                        },
                    )),
            )
            .child(
                div()
                    .mx(px(20.0))
                    .my(px(18.0))
                    .h(px(1.0))
                    .bg(rgb(theme.border)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(20.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme.muted))
                                    .child("音乐文件夹"),
                            )
                            .when(has_folders, |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(999.0))
                                        .bg(rgb(theme.surface_raised))
                                        .text_xs()
                                        .text_color(rgb(count_color))
                                        .child(count_label),
                                )
                            }),
                    )
                    .when(!has_folders, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.muted))
                                .child("尚未添加音乐文件夹"),
                        )
                    })
                    .children(folder_rows)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .pt(px(2.0))
                            .child(button(
                                theme,
                                ButtonSpec::label(
                                    "pick-folder",
                                    ButtonKind::Action,
                                    if self.browser.picking_folder {
                                        "选择中…"
                                    } else {
                                        "添加文件夹"
                                    },
                                )
                                .primary()
                                .enabled(!self.browser.picking_folder),
                                cx,
                                |view, _| view.pick_folder(),
                            ))
                            .when(has_folders, |this| {
                                this.child(button(
                                    theme,
                                    ButtonSpec::label("rescan", ButtonKind::Action, "重新扫描")
                                        .enabled(
                                            !self.browser.scanning_request
                                                && !self.browser.picking_folder,
                                        ),
                                    cx,
                                    |view, _| view.rescan_library(),
                                ))
                            })
                            .when(self.analyzer == AnalyzerState::Missing, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme.danger))
                                        .child("分析器未安装"),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .mx(px(20.0))
                    .my(px(14.0))
                    .h(px(1.0))
                    .bg(rgb(theme.border)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(12.0))
                            .pb(px(4.0))
                            .child(div().text_xs().text_color(rgb(theme.muted)).child("歌单"))
                            .child({
                                let enabled = self.browser.playlist_input.is_none();
                                div()
                                    .id("new-playlist")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .px(px(14.0))
                                    .py(px(7.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(theme.surface_raised))
                                    .text_sm()
                                    .text_color(rgb(theme.text))
                                    .opacity(if enabled { 1.0 } else { 0.45 })
                                    .when(enabled, |this| {
                                        this.cursor_pointer()
                                            .hover(|this| this.bg(rgb(theme.border)))
                                            .on_click(cx.listener(|view, _event, window, cx| {
                                                view.begin_create_playlist(cx);
                                                if let Some(input) =
                                                    view.browser.playlist_input.as_ref()
                                                {
                                                    let handle = cx
                                                        .read_entity(input, |input, cx| {
                                                            input.focus_handle(cx)
                                                        });
                                                    window.focus(&handle);
                                                }
                                            }))
                                    })
                                    .child("新建")
                            }),
                    )
                    .when(self.browser.playlist_input.is_some(), |this| {
                        let input = self.browser.playlist_input.clone();
                        this.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .px(px(8.0))
                                .pb(px(6.0))
                                .when(input.is_some(), |this| this.child(input.clone().unwrap()))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(button(
                                            theme,
                                            ButtonSpec::label(
                                                "save-playlist",
                                                ButtonKind::Action,
                                                "创建",
                                            )
                                            .primary(),
                                            cx,
                                            |view, cx| view.save_new_playlist(cx),
                                        ))
                                        .child(button(
                                            theme,
                                            ButtonSpec::label(
                                                "cancel-playlist",
                                                ButtonKind::Action,
                                                "取消",
                                            ),
                                            cx,
                                            |view, cx| view.cancel_create_playlist(cx),
                                        )),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("sidebar-playlists")
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .max_h(px(240.0))
                            .overflow_y_scroll()
                            .children(self.catalog.playlists().iter().map(|playlist| {
                                playlist_sidebar_item(
                                    playlist,
                                    self.browser.selected_playlist.as_deref()
                                        == Some(playlist.id.as_str()),
                                    theme,
                                    cx,
                                )
                            })),
                    ),
            )
            .child(div().flex_1())
            .into_any_element()
    }

    fn render_library_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        if self.browser.rename_playlist_focus_pending
            && let Some(input) = self.browser.rename_playlist_input.as_ref()
        {
            let handle = cx.read_entity(input, |input, cx| input.focus_handle(cx));
            window.focus(&handle);
            self.browser.rename_playlist_focus_pending = false;
        }
        let library = self.catalog.library();
        let scanning = library.total > library.processed;
        let card_open =
            self.browser.library_card_open && self.browser.library_playback_song.is_some();

        let mut tab_row = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(button(
                theme,
                ButtonSpec::label("tab-all", ButtonKind::Chip, "全部")
                    .active(self.browser.library_tab == LibraryTab::All),
                cx,
                |view, cx| view.set_library_tab(LibraryTab::All, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label("tab-artists", ButtonKind::Chip, "歌手")
                    .active(self.browser.library_tab == LibraryTab::Artists),
                cx,
                |view, cx| view.set_library_tab(LibraryTab::Artists, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label("tab-albums", ButtonKind::Chip, "专辑")
                    .active(self.browser.library_tab == LibraryTab::Albums),
                cx,
                |view, cx| view.set_library_tab(LibraryTab::Albums, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label("tab-ready", ButtonKind::Chip, "可唱")
                    .active(self.browser.library_tab == LibraryTab::Ready),
                cx,
                |view, cx| view.set_library_tab(LibraryTab::Ready, cx),
            ));
        let queue_label = "播放列表".to_string();
        tab_row = tab_row.child(button(
            theme,
            ButtonSpec::label("library-queue", ButtonKind::Action, queue_label).tone(
                if self.browser.queue_open {
                    ButtonTone::Primary
                } else {
                    ButtonTone::Neutral
                },
            ),
            cx,
            |view, cx| view.toggle_queue(cx),
        ));
        if let Some(input) = self.browser.search_input.as_ref() {
            tab_row = tab_row.child(div().flex_1()).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .w(px(250.0))
                    .child(div().flex_1().min_w(px(0.0)).child(input.clone()))
                    .when(!self.browser.search_query.is_empty(), |this| {
                        this.child(button(
                            theme,
                            ButtonSpec::label("clear-search", ButtonKind::Icon, "✕"),
                            cx,
                            |view, cx| view.clear_search(cx),
                        ))
                    }),
            );
        }

        let mut header = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(10.0))
            .px(px(32.0))
            .pt(px(24.0))
            .pb(px(14.0))
            .child(tab_row);

        if let Some(playlist) = self.browser.selected_playlist.as_deref().and_then(|id| {
            self.catalog
                .playlists()
                .iter()
                .find(|playlist| playlist.id == id)
        }) {
            let confirming =
                self.browser.confirm_delete_playlist.as_deref() == Some(playlist.id.as_str());
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_sm()
                            .text_color(rgb(theme.accent))
                            .child(format!(
                                "歌单：{} · {} 首",
                                playlist.name,
                                playlist.song_ids.len()
                            )),
                    )
                    .child(div().flex_1())
                    .child(button(
                        theme,
                        ButtonSpec::label("play-playlist", ButtonKind::Action, "播放歌单")
                            .primary()
                            .enabled(!playlist.song_ids.is_empty()),
                        cx,
                        |view, cx| view.play_selected_playlist(cx),
                    ))
                    .child(button(
                        theme,
                        ButtonSpec::label("rename-playlist", ButtonKind::Action, "重命名"),
                        cx,
                        |view, cx| view.begin_rename_playlist(cx),
                    ))
                    .child(button(
                        theme,
                        ButtonSpec::label(
                            "delete-playlist",
                            ButtonKind::Action,
                            if confirming {
                                "确认删除"
                            } else {
                                "删除歌单"
                            },
                        ),
                        cx,
                        |view, cx| view.delete_selected_playlist(cx),
                    )),
            );
        }

        let column_header = song_table_header(theme);

        let list: AnyElement = if self.catalog.rows().is_empty() {
            let no_folders = library.folders.is_empty();
            let hint = if no_folders {
                "先在左侧添加音乐文件夹"
            } else if scanning {
                "正在读取歌曲信息…"
            } else if !self.browser.search_query.is_empty() {
                "没有匹配的歌曲"
            } else if self.browser.selected_playlist.is_some() {
                "这个播放列表还没有歌曲"
            } else if self.browser.library_tab == LibraryTab::Ready {
                "还没有分析完成、可以演唱的歌曲"
            } else {
                "这些文件夹里还没有歌曲"
            };
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_1()
                .gap(px(10.0))
                .px(px(32.0))
                .child(div().text_lg().text_color(rgb(theme.muted)).child(hint))
                .when(no_folders, |this| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme.muted))
                            .child("支持 mp3、flac、wav、m4a 等常见格式"),
                    )
                })
                .into_any_element()
        } else {
            // Virtualised: only the visible rows are built, so scrolling and
            // re-rendering stay cheap and hidden cover art is never decoded.
            uniform_list(
                "library-song-list",
                self.catalog.rows().len(),
                cx.processor(|view: &mut RootView, range: Range<usize>, _window, cx| {
                    let playing_id = if view.main.snapshot().transport.playing {
                        view.main.song_id().map(str::to_string)
                    } else {
                        None
                    };
                    range
                        .map(|row_index| match &view.catalog.rows()[row_index] {
                            LibraryRow::Header(title) => {
                                library_row_frame(library_group_header(view.theme, title))
                            }
                            LibraryRow::Song { index, number } => {
                                let song = &view.catalog.songs()[*index];
                                library_row_frame(library_song_row(
                                    view.theme,
                                    song,
                                    *number,
                                    view.catalog.selected_id() == Some(song.id.as_str()),
                                    playing_id.as_deref() == Some(song.id.as_str()),
                                    SongRowMode::Library,
                                    cx,
                                ))
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .px(px(16.0))
            .pb(px(if card_open { 140.0 } else { 16.0 }))
            .track_scroll(self.browser.library_scroll.clone())
            .into_any_element()
        };

        let list_area = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .child(list)
            .child(self.render_list_scrollbar(self.library_scroll_handle(), cx));

        let mut page = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .bg(rgb(theme.background))
            .child(header)
            .child(column_header)
            .child(list_area);

        if card_open {
            page = page.child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .right(px(12.0))
                    .bottom(px(12.0))
                    .occlude()
                    .child(self.render_library_transport(cx)),
            );
        }

        page.into_any_element()
    }

    /// Rebuilds the flat, pre-sorted row list used by the virtualised library.
    /// Rendering must never sort the whole library per frame.
    pub(crate) fn rebuild_library_rows(&mut self) {
        self.browser.rebuild_library_rows(&mut self.catalog);
    }

    fn toggle_library_sidebar(&mut self, cx: &mut Context<Self>) {
        self.browser.toggle_library_sidebar();
        cx.notify();
    }

    fn set_library_tab(&mut self, tab: LibraryTab, cx: &mut Context<Self>) {
        if self.browser.set_library_tab(tab, &mut self.catalog) {
            cx.notify();
        }
    }

    fn library_scroll_handle(&self) -> ScrollHandle {
        self.browser.library_scroll_handle()
    }

    fn queue_scroll_handle(&self) -> ScrollHandle {
        self.browser.queue_scroll_handle()
    }

    pub(crate) fn render_song_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.browser.song_menu.as_ref()?;
        let song = self.catalog.song(&menu.song_id)?;
        let theme = self.theme;
        let current_playlist_has_song = self
            .browser
            .selected_playlist
            .as_deref()
            .and_then(|id| {
                self.catalog
                    .playlists()
                    .iter()
                    .find(|playlist| playlist.id == id)
            })
            .is_some_and(|playlist| playlist.song_ids.iter().any(|id| id == &song.id));

        let width = 200.0;
        let height = 300.0 + if current_playlist_has_song { 30.0 } else { 0.0 };
        let viewport = window.viewport_size();
        let x = menu
            .x
            .clamp(8.0, (f32::from(viewport.width) - width - 8.0).max(8.0));
        let y = menu
            .y
            .clamp(8.0, (f32::from(viewport.height) - height - 8.0).max(8.0));

        let can_play = !song.path.is_empty();
        let can_enter = song.status == SongStatus::Ready;
        let can_analyze = !matches!(song.status, SongStatus::Queued | SongStatus::Analyzing);
        let analyze_label = if song.status == SongStatus::Ready {
            "重新分析"
        } else if song.status == SongStatus::Failed {
            "重试分析"
        } else {
            "分析"
        };

        let id_play = song.id.clone();
        let id_next = song.id.clone();
        let id_enter = song.id.clone();
        let id_analyze = song.id.clone();
        let id_reveal = song.id.clone();

        let mut items = div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(song_menu_item(
                "song-menu-play",
                theme,
                "播放",
                can_play,
                true,
                cx,
                move |view, cx| view.play_song(id_play.clone(), cx),
            ))
            .child(song_menu_item(
                "song-menu-next",
                theme,
                "添加到播放列表",
                can_play,
                true,
                cx,
                move |view, cx| view.queue_song_next(id_next.clone(), cx),
            ))
            .child(song_menu_item(
                "song-menu-enter",
                theme,
                "进入演唱",
                can_enter,
                true,
                cx,
                move |view, cx| {
                    view.close_overlay(OverlayId::SongMenu);
                    view.enter_song(id_enter.clone(), cx);
                },
            ));

        if can_analyze {
            items = items.child(song_menu_item(
                "song-menu-analyze",
                theme,
                analyze_label,
                true,
                true,
                cx,
                move |view, cx| view.analyze_song(id_analyze.clone(), cx),
            ));
        }

        items = items.child(song_menu_item(
            "song-menu-reveal",
            theme,
            "在文件夹中显示",
            true,
            true,
            cx,
            move |view, _| view.reveal_song(id_reveal.clone()),
        ));

        items = items.child(
            div()
                .mx(px(6.0))
                .my(px(4.0))
                .h(px(1.0))
                .bg(rgb(theme.border)),
        );
        let playlist_open = menu.playlist_open;
        items = items.child(
            div()
                .id("song-menu-add-playlist")
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .h(px(SONG_MENU_ITEM_HEIGHT))
                .rounded(px(5.0))
                .bg(rgb(if playlist_open {
                    theme.surface_raised
                } else {
                    theme.surface
                }))
                .text_sm()
                .text_color(rgb(theme.text))
                .cursor_pointer()
                .hover(|this| this.bg(rgb(theme.surface_raised)))
                .on_hover(cx.listener(|view, hovered: &bool, _window, cx| {
                    if *hovered
                        && let Some(menu) = view.browser.song_menu.as_mut()
                        && !menu.playlist_open
                    {
                        menu.playlist_open = true;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(|view, _event, _window, cx| {
                    if let Some(menu) = view.browser.song_menu.as_mut() {
                        menu.playlist_open = !menu.playlist_open;
                    }
                    cx.notify();
                }))
                .child("添加到歌单")
                .child(div().text_xs().text_color(rgb(theme.muted)).child("▸")),
        );

        if current_playlist_has_song {
            let song_id = song.id.clone();
            items = items.child(song_menu_item(
                "playlist-remove-current",
                theme,
                "从当前歌单移除",
                true,
                true,
                cx,
                move |view, cx| {
                    view.remove_song_from_current_playlist(song_id.clone(), cx);
                },
            ));
        }

        let panel = div()
            .flex()
            .flex_col()
            .w(px(width))
            .p(px(6.0))
            .rounded(px(8.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(theme.border))
            .occlude()
            .child(items);

        let submenu_width = 180.0;
        let submenu_height = 52.0 + self.catalog.playlists().len().min(8) as f32 * 34.0;
        let submenu_x = if x + width + submenu_width <= f32::from(viewport.width) - 8.0 {
            x + width
        } else {
            (x - submenu_width).max(8.0)
        };
        let items_before_playlist = 4 + if can_analyze { 1 } else { 0 };
        let playlist_item_top = 6.0
            + items_before_playlist as f32 * SONG_MENU_ITEM_HEIGHT
            + (items_before_playlist - 1) as f32
            + 1.0
            + 9.0
            + 1.0;
        let submenu_y = (y + playlist_item_top)
            .min((f32::from(viewport.height) - submenu_height - 8.0).max(8.0));
        let submenu = if menu.playlist_open {
            let mut list = div()
                .id("song-menu-playlists")
                .flex()
                .flex_col()
                .gap(px(1.0))
                .max_h(px(260.0))
                .overflow_y_scroll();
            if self.catalog.playlists().is_empty() {
                list = list.child(
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .child("还没有歌单"),
                );
            } else {
                list = list.children(self.catalog.playlists().iter().map(|playlist| {
                    let playlist_id = playlist.id.clone();
                    let song_id = song.id.clone();
                    song_menu_item(
                        SharedString::from(format!("song-menu-playlist-{}", playlist.id)),
                        theme,
                        &playlist.name,
                        true,
                        false,
                        cx,
                        move |view, cx| {
                            view.add_song_to_playlist(playlist_id.clone(), song_id.clone(), cx);
                        },
                    )
                }));
            }

            Some(
                div()
                    .flex()
                    .flex_col()
                    .w(px(submenu_width))
                    .p(px(6.0))
                    .rounded(px(8.0))
                    .bg(rgb(theme.surface))
                    .border_1()
                    .border_color(rgb(theme.border))
                    .occlude()
                    .child(list)
                    .into_any_element(),
            )
        } else {
            None
        };

        Some(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .child(
                    div()
                        .id("song-menu-backdrop")
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .on_hover(cx.listener(|view, hovered: &bool, _window, cx| {
                            if *hovered
                                && let Some(menu) = view.browser.song_menu.as_mut()
                                && menu.playlist_open
                            {
                                menu.playlist_open = false;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, _, cx| {
                                view.close_overlay(OverlayId::SongMenu);
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, _, _, cx| {
                                view.close_overlay(OverlayId::SongMenu);
                                cx.notify();
                            }),
                        ),
                )
                .child(div().absolute().left(px(x)).top(px(y)).child(panel))
                .when(submenu.is_some(), |this| {
                    this.child(
                        div()
                            .absolute()
                            .left(px(submenu_x))
                            .top(px(submenu_y))
                            .child(submenu.unwrap_or_else(|| div().into_any_element())),
                    )
                })
                .into_any_element(),
        )
    }

    pub(crate) fn render_playlist_rename_overlay(&self, cx: &Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(input) = self.browser.rename_playlist_input.as_ref() else {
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
                        .child("重命名歌单"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .child("输入新的歌单名称，保存后立即生效。"),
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
                                "rename-playlist-overlay-save",
                                ButtonKind::Action,
                                "保存名称",
                            )
                            .primary(),
                            cx,
                            |view, cx| view.save_rename_playlist(cx),
                        ))
                        .child(button(
                            theme,
                            ButtonSpec::label(
                                "rename-playlist-overlay-cancel",
                                ButtonKind::Action,
                                "取消",
                            ),
                            cx,
                            |view, cx| view.cancel_rename_playlist(cx),
                        )),
                )
                .into_any_element(),
        )
    }

    fn render_queue_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(id) = self.browser.queue.items().get(index) else {
            return div().into_any_element();
        };
        let song = self.catalog.song(id);
        let title = song
            .map(|song| song.title.clone())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "未知歌曲".to_string());
        let artist = song.map(display_artist).unwrap_or_default();
        let current = self.browser.queue.index() == Some(index);
        let playing_current = current && self.main.snapshot().transport.playing;
        let drag_title = title.clone();
        let drag_artist = artist.clone();

        div()
            .id(SharedString::from(format!("queue-row-{index}")))
            .flex()
            .items_center()
            .gap(px(6.0))
            .w_full()
            .h(px(QUEUE_ROW_HEIGHT))
            .p(px(6.0))
            .rounded(px(6.0))
            .cursor_move()
            .bg(rgb(if current {
                theme.surface
            } else {
                theme.surface_raised
            }))
            .border_1()
            .border_color(rgb(if current {
                theme.accent
            } else {
                theme.surface_raised
            }))
            .on_drag(index, move |index: &usize, position, _, cx| {
                let preview_title = drag_title.clone();
                let preview_artist = drag_artist.clone();
                let preview_index = *index;
                cx.new(move |_| QueueDragPreview {
                    position,
                    index: preview_index,
                    title: preview_title,
                    artist: preview_artist,
                    current,
                    theme,
                })
            })
            .on_drop(cx.listener(move |view, source: &usize, _, cx| {
                view.move_queue_item_to(*source, index, cx);
            }))
            .child(
                div()
                    .w(px(20.0))
                    .text_xs()
                    .text_color(rgb(if current { theme.accent } else { theme.muted }))
                    .child((index + 1).to_string()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(if current { theme.accent } else { theme.text }))
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .truncate()
                            .child(artist),
                    ),
            )
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("queue-play-{index}")),
                    ButtonKind::Icon,
                    if playing_current { "❚❚" } else { "▶" },
                ),
                cx,
                move |view, cx| view.toggle_queue_item(index, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("queue-remove-{index}")),
                    ButtonKind::Icon,
                    "✕",
                ),
                cx,
                move |view, cx| view.remove_queue_item(index, cx),
            ))
            .into_any_element()
    }

    pub(crate) fn render_queue_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let list: AnyElement = if self.browser.queue.is_empty() {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(theme.muted))
                .child("播放列表为空。右键歌曲选择“添加到播放列表”即可加入。")
                .into_any_element()
        } else {
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.0))
                        .pr(px(16.0))
                        .child(
                            uniform_list(
                                "playback-queue-list",
                                self.browser.queue.len(),
                                cx.processor(
                                    |view: &mut RootView, range: Range<usize>, _window, cx| {
                                        range
                                            .map(|index| view.render_queue_row(index, cx))
                                            .collect::<Vec<_>>()
                                    },
                                ),
                            )
                            .flex_1()
                            .w_full()
                            .track_scroll(self.browser.queue_scroll.clone()),
                        ),
                )
                .child(self.render_list_scrollbar(self.queue_scroll_handle(), cx))
                .into_any_element()
        };

        div()
            .absolute()
            .top(px(64.0))
            .right(px(12.0))
            .bottom(px(12.0))
            .w(px(380.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(theme.border))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme.text))
                            .child(format!("播放列表 · {} 首", self.browser.queue.len())),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(button(
                                theme,
                                ButtonSpec::label("play-queue", ButtonKind::Action, "播放")
                                    .primary()
                                    .enabled(!self.browser.queue.is_empty()),
                                cx,
                                |view, cx| view.play_queue_item(0, cx),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label("clear-queue", ButtonKind::Action, "清空")
                                    .enabled(!self.browser.queue.is_empty()),
                                cx,
                                |view, cx| view.clear_queue(cx),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label("close-queue", ButtonKind::Icon, "✕"),
                                cx,
                                |view, cx| view.toggle_queue(cx),
                            )),
                    ),
            )
            .child(list)
            .into_any_element()
    }
}
fn playlist_sidebar_item(
    playlist: &PlaylistView,
    active: bool,
    theme: Theme,
    cx: &Context<RootView>,
) -> AnyElement {
    let id = playlist.id.clone();
    let name = playlist.name.clone();
    let count = playlist.song_ids.len();

    div()
        .id(SharedString::from(format!("playlist-{}", playlist.id)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .bg(rgb(if active {
            theme.surface_raised
        } else {
            theme.surface
        }))
        .text_sm()
        .text_color(rgb(if active { theme.text } else { theme.muted }))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_click(cx.listener(move |view, _event, _window, cx| {
            view.select_playlist(Some(id.clone()), cx);
        }))
        .child(div().flex_1().min_w(px(0.0)).truncate().child(name))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(count.to_string()),
        )
        .into_any_element()
}

fn library_source_item(
    id: &'static str,
    theme: Theme,
    label: &'static str,
    active: bool,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(6.0))
        .bg(rgb(if active {
            theme.surface_raised
        } else {
            theme.surface
        }))
        .text_sm()
        .text_color(rgb(if active { theme.text } else { theme.muted }))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(theme.surface_raised)))
        .on_click(cx.listener(move |view, _event, _window, cx| handler(view, cx)))
        .child(label.to_string())
        .into_any_element()
}

fn library_group_header(theme: Theme, title: &str) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .h(px(60.0))
        .px(px(16.0))
        .child(
            div()
                .flex_shrink_0()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .child(title.to_string()),
        )
        .child(div().flex_1().h(px(1.0)).bg(rgb(theme.border)))
        .into_any_element()
}

fn song_menu_item(
    id: impl Into<SharedString>,
    theme: Theme,
    label: &str,
    enabled: bool,
    close_submenu: bool,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    let id: SharedString = id.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .w_full()
        .h(px(SONG_MENU_ITEM_HEIGHT))
        .px(px(10.0))
        .rounded(px(5.0))
        .text_sm()
        .text_color(rgb(if enabled { theme.text } else { theme.muted }))
        .opacity(if enabled { 1.0 } else { 0.45 })
        .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
            if close_submenu
                && *hovered
                && let Some(menu) = view.browser.song_menu.as_mut()
                && menu.playlist_open
            {
                menu.playlist_open = false;
                cx.notify();
            }
        }))
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(|this| this.bg(rgb(theme.surface_raised)))
                .on_click(cx.listener(move |view, _event, _window, cx| {
                    view.close_overlay(OverlayId::SongMenu);
                    handler(view, cx);
                    cx.notify();
                }))
        })
        .child(div().truncate().child(label.to_string()))
        .into_any_element()
}
