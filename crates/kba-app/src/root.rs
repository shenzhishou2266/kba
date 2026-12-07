//! Root view: first-run setup wizard, then the library / stage shell.
//!
//! All `app-core` work happens on worker threads. The view owns a channel that
//! workers push snapshots into, and a GPUI task drains it on the main thread.

mod audio_prefs;
mod catalog;
mod cover_cache;
mod leaderboard_panel;
mod library_browser;
mod overlay_host;
mod playback_flow;
mod recordings_store;
mod screens;
mod sing_stage;
mod status_line;
mod works_panel;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PathBuilder, Render, ScrollHandle,
    SharedString, Window, actions, canvas, div, image_cache, img, point, prelude::*, px, quad,
    relative, rgb, rgba, size, transparent_black,
};
use kba_audio::Player;
use kba_core::{
    AnalyzerState, AudioPathsView, LibraryView, LyricSegment, RecordingView, SongStatus,
};
use kba_ui::button::{ButtonKind, ButtonSpec};
use kba_ui::theme::{Theme, ThemeMode};
use kba_ui::widgets as ui;

use crate::play_queue::LoopMode;
use crate::playback_session::PlaybackSession;
use crate::requests::{self, LyricsScope, RequestEvent, RequestPayload, Requests, Resource};
use crate::task_slot;
use crate::text_input::TextInput;

use audio_prefs::AudioPreferences;
use catalog::{Catalog, library_signature};
use cover_cache::CoverCache;
pub(crate) use leaderboard_panel::{LeaderboardPanel, LeaderboardTab};
use library_browser::{LibraryBrowser, LibraryTab};
use overlay_host::{OverlayHost, OverlayId};
use playback_flow::{PlaybackEffect, PlaybackFlow};
use recordings_store::RecordingsStore;
use screens::kit::{active_lyric_index, format_duration};
use screens::leaderboard::LeaderboardRecordingFilter;
use screens::setup::SetupPanel;
use sing_stage::SingStage;
use status_line::StatusLine;
use works_panel::{RemixError, RemixSource, WorksPanel, review_load_from};

const LYRIC_LINE_HEIGHT: f32 = 54.0;
const LYRIC_CENTER_PAD: f32 = 180.0;

actions!(root, [CloseTopOverlay]);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Screen {
    #[default]
    Library,
    SingPicker,
    Sing,
    Leaderboard,
    Works,
    Remix,
    Settings,
}

/// Where the user was going when an unsaved take triggered the save prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingLeave {
    SingPicker,
    Library,
    Leaderboard,
    Works,
    Settings,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackTarget {
    Sing,
    Library,
    Works,
}

impl PlaybackTarget {
    fn key(self) -> &'static str {
        match self {
            Self::Sing => "sing",
            Self::Library => "library",
            Self::Works => "works",
        }
    }
}

/// A song/recording shown in the reusable playback card.
struct PlayerCard<'a> {
    target: PlaybackTarget,
    title: &'a str,
    subtitle: String,
    cover: Option<&'a str>,
    position_ms: u64,
    duration_ms: u64,
    playing: bool,
    ready: bool,
    lyrics: &'a [LyricSegment],
    lyrics_position_ms: u32,
    lyrics_loading: bool,
    status: String,
}

#[derive(Clone, Copy, Debug)]
struct ScrollDrag {
    grab: f32,
    track_top: f32,
    travel: f32,
    max_offset: f32,
}

/// One cache group the settings screen can clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheKind {
    Lyrics,
    Songs,
    Videos,
    Models,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GainChannel {
    Instrumental,
    Microphone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewChannel {
    Backing,
    Vocal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MixerTarget {
    Gain(GainChannel),
    Review(ReviewChannel),
}

/// Messages sent from worker threads back to the view.
enum BackendEvent {
    SetupProgress(kba_bridge::SetupProgress),
    SetupDone(Result<(), String>),
    Library(Result<LibraryView, String>),
    FolderPicked(Option<PathBuf>),
    ScanStarted(Result<(), String>),
    Enqueued(Result<(), String>),
    Request(RequestEvent),
    RecordingDeleted(Result<String, String>),
    RecordingExported(Result<String, String>),
    RecordingRenamed(Result<(String, String), String>),
    CacheCleared {
        kind: CacheKind,
        result: Result<usize, String>,
    },
    RemixReady {
        recording: RecordingView,
        source: Result<RemixSource, RemixError>,
    },
}

impl From<RequestEvent> for BackendEvent {
    fn from(event: RequestEvent) -> Self {
        Self::Request(event)
    }
}

pub struct RootView {
    theme: Theme,
    theme_mode: ThemeMode,
    analyzer: AnalyzerState,
    data_dir: String,

    focus_handle: FocusHandle,
    ready: bool,
    screen: Screen,
    setup_panel: SetupPanel,

    catalog: Catalog,
    browser: LibraryBrowser,
    requests: Requests,
    sing_stage: SingStage,
    main: PlaybackSession,
    audio_prefs: AudioPreferences,
    overlays: OverlayHost,
    input_devices: Vec<String>,

    recordings_store: RecordingsStore,
    playback_flow: PlaybackFlow,
    leaderboard_panel: LeaderboardPanel,
    leaderboard_recordings: Option<LeaderboardRecordingFilter>,
    works_panel: WorksPanel,
    status_line: StatusLine,
    cover_cache: Entity<CoverCache>,
    cache_stats: Option<kba_bridge::CacheStatsView>,
    cache_confirm: Option<CacheKind>,
    cache_clearing: Option<CacheKind>,

    save_prompt: Option<PendingLeave>,
    seek_hover: Option<(PlaybackTarget, f32)>,

    events: Sender<BackendEvent>,
    stop: Arc<AtomicBool>,
    library_poller_started: bool,
    poll_wake: Option<Sender<()>>,
}

impl RootView {
    pub fn new(ready: bool, cx: &mut Context<Self>) -> Self {
        let (events, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let poll_stop = Arc::clone(&stop);
        cx.spawn(async move |this, cx| {
            loop {
                if poll_stop.load(Ordering::Relaxed) {
                    break;
                }

                let mut events = Vec::new();
                while let Ok(event) = receiver.try_recv() {
                    events.push(event);
                }

                let alive = this
                    .update(cx, |view, cx| {
                        let mut changed = false;
                        for event in events {
                            changed |= view.handle_event(event);
                        }
                        changed |= view.tick_audio(cx);
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
            }
        })
        .detach();

        let ui_settings = kba_bridge::ui_settings();
        let theme_mode = ThemeMode::from_setting(&ui_settings.theme);
        let theme = Theme::for_mode(theme_mode);

        let mut browser = LibraryBrowser::default();
        browser.search_input =
            Some(cx.new(|cx| TextInput::new_pill(cx, "", "搜索歌曲、歌手或专辑", theme)));

        let leaderboard_panel = LeaderboardPanel::new(
            cx.new(|cx| TextInput::new_pill(cx, "", "搜索歌曲、歌手或演唱者", theme)),
        );
        let cover_cache = CoverCache::new(cx);

        let mut view = Self {
            theme,
            theme_mode,
            analyzer: if ready {
                AnalyzerState::Ready
            } else {
                AnalyzerState::Missing
            },
            data_dir: kba_bridge::data_dir().display().to_string(),

            focus_handle: cx.focus_handle(),
            ready,
            screen: Screen::Library,
            setup_panel: SetupPanel::default(),

            catalog: Catalog::default(),
            browser,
            requests: Requests::new(),
            sing_stage: SingStage::new(),
            main: PlaybackSession::new(),
            audio_prefs: AudioPreferences::new(),
            overlays: OverlayHost::new(),
            input_devices: Vec::new(),

            recordings_store: RecordingsStore::default(),
            playback_flow: PlaybackFlow::default(),
            leaderboard_panel,
            leaderboard_recordings: None,
            works_panel: WorksPanel::new(),
            status_line: StatusLine::default(),
            cover_cache,
            cache_stats: None,
            cache_confirm: None,
            cache_clearing: None,

            save_prompt: None,
            seek_hover: None,

            events,
            stop,
            library_poller_started: false,
            poll_wake: None,
        };

        let weak_view = cx.weak_entity();
        App::on_action::<CloseTopOverlay>(cx, move |_: &CloseTopOverlay, cx: &mut App| {
            weak_view
                .update(cx, |view, cx| view.close_top_overlay(cx))
                .ok();
        });

        if ready {
            view.start_library_poller();
            view.request_playlists();
            view.request_audio_settings();
        }

        view
    }

    // ─── Worker plumbing ─────────────────────────────────────────────

    fn start_library_poller(&mut self) {
        if self.library_poller_started {
            return;
        }
        self.library_poller_started = true;

        let (wake, wake_rx) = mpsc::channel();
        self.poll_wake = Some(wake);

        let events = self.events.clone();
        let stop = Arc::clone(&self.stop);
        std::thread::spawn(move || {
            // Only a fingerprint of the last published snapshot is kept: hashing
            // the incoming view is cheaper than cloning the whole library, and
            // the view itself is moved into the channel below.
            let mut last_signature: Option<u64> = None;
            // A wake means the UI just changed something (scan, enqueue). Keep
            // polling quickly for a moment so the very first "scanning" state is
            // picked up even before app-core has published its counters.
            let mut fast_until = Instant::now() + Duration::from_secs(5);
            while !stop.load(Ordering::Relaxed) {
                let view = kba_bridge::library_view();
                let busy = view.as_ref().is_ok_and(|view| {
                    view.total > view.processed
                        || view.songs.iter().any(|song| {
                            matches!(song.status, SongStatus::Queued | SongStatus::Analyzing)
                        })
                });
                let signature = view.as_ref().ok().map(library_signature);
                let unchanged = signature.is_some() && signature == last_signature;
                if !unchanged {
                    if events.send(BackendEvent::Library(view)).is_err() {
                        break;
                    }
                    // An error is published every time and does not replace the
                    // last good signature, matching the previous behaviour.
                    if signature.is_some() {
                        last_signature = signature;
                    }
                }

                // Scanning and per-song analysis progress change on their own;
                // poll those quickly, then back off so an idle app stops
                // re-reading the database twice a second.
                let wait = if busy || Instant::now() < fast_until {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(5)
                };
                match wake_rx.recv_timeout(wait) {
                    Ok(()) => {
                        fast_until = Instant::now() + Duration::from_secs(3);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    }

    fn wake_library_poller(&self) {
        if let Some(wake) = self.poll_wake.as_ref() {
            let _ = wake.send(());
        }
    }

    fn add_library_folder(&mut self, path: PathBuf) {
        if self.browser.scanning_request {
            return;
        }
        self.browser.scanning_request = true;
        self.status_line
            .info(format!("正在添加 {}…", path.display()));

        task_slot::spawn(self.events.clone(), move || {
            BackendEvent::ScanStarted(kba_bridge::add_library_folder(&path))
        });
    }

    fn rescan_library(&mut self) {
        if self.browser.scanning_request {
            return;
        }
        self.browser.scanning_request = true;
        self.status_line.info("正在重新扫描音乐文件夹…".to_string());

        task_slot::spawn(self.events.clone(), || {
            BackendEvent::ScanStarted(kba_bridge::rescan_library())
        });
    }

    fn remove_library_folder(&mut self, path: PathBuf) {
        if self.browser.scanning_request {
            return;
        }
        self.browser.scanning_request = true;
        self.status_line
            .info(format!("正在移除 {}…", path.display()));

        task_slot::spawn(self.events.clone(), move || {
            BackendEvent::ScanStarted(kba_bridge::remove_library_folder(&path))
        });
    }

    fn request_audio_paths(&mut self, id: String) {
        let Some(ticket) = self.requests.audio_paths(&id) else {
            return;
        };
        self.sing_stage.clear_audio_error();

        let song_id = id.clone();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::AudioPaths {
                result: kba_bridge::audio_paths(&id),
                song_id,
            }
        });
    }

    fn request_lyrics(&mut self, id: String) {
        if self.sing_stage.owns_lyrics(&id) {
            return;
        }
        let Some(ticket) = self.requests.lyrics(LyricsScope::Sing, &id) else {
            return;
        };

        let song_id = id.clone();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Lyrics {
                scope: LyricsScope::Sing,
                result: kba_bridge::lyrics_for_song(&id),
                song_id,
            }
        });
    }

    fn request_library_lyrics(&mut self, song_id: String) {
        if self.browser.library_lyrics_for.as_deref() == Some(song_id.as_str()) {
            return;
        }
        let Some(ticket) = self.requests.lyrics(LyricsScope::Library, &song_id) else {
            return;
        };
        self.browser.library_lyrics.clear();
        self.browser.library_lyrics_for = None;

        let requested = song_id.clone();
        requests::spawn(self.events.clone(), ticket, move || {
            RequestPayload::Lyrics {
                scope: LyricsScope::Library,
                result: kba_bridge::lyrics_for_song(&requested),
                song_id,
            }
        });
    }

    /// Makes sure the audio thread holds the stems for the selected song.
    fn ensure_player(&mut self, paths: &AudioPathsView) {
        let Some(id) = self.catalog.selected_song().map(|song| song.id.clone()) else {
            return;
        };
        if self.main.player().is_some()
            && !self.main.is_preview()
            && self.main.song_id() == Some(id.as_str())
        {
            return;
        }

        let gains = self.audio_prefs.intended_gains();
        let mic_monitor = self.main.snapshot().microphone.monitoring;
        let key_shift = self.audio_prefs.key_shift(self.main.snapshot());
        let result = self.main.load_stems(
            paths,
            id,
            self.audio_prefs.settings(),
            gains,
            mic_monitor,
            key_shift,
        );

        match result {
            Ok(()) => {}
            Err(error) => {
                self.status_line.error(format!("启动音频引擎失败：{error}"));
            }
        }
    }

    fn tick_audio(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;

        changed |= self.status_line.tick(Instant::now());

        if self.screen == Screen::Library
            && let Some(input) = self.browser.search_input.as_ref()
        {
            let query = cx.read_entity(input, |input, _| input.content().trim().to_string());
            changed |= self.browser.set_search(query, &mut self.catalog);
        }

        if self.screen == Screen::Leaderboard {
            let query = self
                .leaderboard_panel
                .leaderboard_search_input
                .as_ref()
                .map(|input| cx.read_entity(input, |input, _| input.content().trim().to_string()));
            if let Some(query) = query
                && self.leaderboard_panel.set_search(query)
            {
                self.rebuild_leaderboard_rows();
                self.leaderboard_panel.reset_scroll();
                changed = true;
            }
        }

        self.playback_flow.begin_tick(self.main.snapshot());
        if self.main.player().is_some() {
            changed |= self.main.refresh();
            changed |= self.audio_prefs.observe(self.main.snapshot());
        }
        let effects = self.playback_flow.tick(self.main.snapshot());
        for effect in effects {
            match effect {
                PlaybackEffect::LatencyMeasured { result_ms, error } => {
                    match result_ms {
                        Some(milliseconds) => {
                            self.status_line
                                .info(format!("测得麦克风延迟 {milliseconds} ms"));
                        }
                        None => {
                            let error = error
                                .unwrap_or_else(|| {
                                    kba_audio::EngineError::Latency("延迟测试失败".to_string())
                                })
                                .to_string();
                            self.status_line.error(error);
                        }
                    }
                    changed = true;
                }
                PlaybackEffect::SaveFinished { error } => {
                    self.request_recordings();
                    if self.screen == Screen::Sing {
                        match error {
                            Some(error) => {
                                self.status_line.error(error.to_string());
                            }
                            None => {
                                self.status_line.info("录音已保存");
                            }
                        }
                    }
                    changed = true;
                }
                PlaybackEffect::TrackEnded => {
                    changed |= self.handle_track_ended(cx);
                }
                PlaybackEffect::StartAutoplay { seek_zero } => {
                    if let Some(player) = self.main.player()
                        && !self.main.snapshot().transport.playing
                    {
                        if seek_zero {
                            player.seek(0);
                        }
                        player.play();
                    }
                    changed = true;
                }
                PlaybackEffect::AutoplayFailed => {
                    changed = true;
                }
            }
        }

        let reference_generation = self.main.snapshot().pitch.reference_generation;
        let reference_ready = self.main.snapshot().pitch.reference_ready;
        let reference_stale = reference_generation != self.sing_stage.generation();
        let reference_track =
            if reference_ready && (reference_stale || !self.sing_stage.is_loaded()) {
                self.main
                    .player()
                    .and_then(|player| player.reference_pitch_track())
            } else {
                None
            };
        changed |= self.sing_stage.sync_reference_pitch(
            reference_generation,
            reference_ready,
            reference_track,
        );
        if matches!(self.screen, Screen::Sing)
            && self.main.snapshot().pitch.reference_is_guide
            && let Some(plan) = self.sing_stage.take_score_plan()
            && let Some(player) = self.main.player()
        {
            player.set_score_plan(plan);
            changed = true;
        }

        changed |= self.works_panel.session_mut().refresh();

        if matches!(self.screen, Screen::Sing | Screen::Remix) {
            changed |= self
                .sing_stage
                .capture_pitch_point(self.main.snapshot(), self.catalog.selected_id());
        }

        if matches!(self.screen, Screen::Sing | Screen::Remix)
            && !self.sing_stage.lyrics().is_empty()
        {
            let now = Instant::now();
            if !self.sing_stage.is_lyrics_held(now) {
                if self.sing_stage.take_lyrics_hold().is_some() {
                    changed = true;
                }
                let position = self
                    .main
                    .snapshot()
                    .transport
                    .position_ms
                    .min(u32::MAX as u64) as u32;
                let index = active_lyric_index(self.sing_stage.lyrics(), position).unwrap_or(0);
                let lyrics_scroll = self.sing_stage.lyrics_scroll();
                let viewport = f32::from(lyrics_scroll.bounds().size.height);
                if viewport > 0.0 {
                    let max_offset = f32::from(lyrics_scroll.max_offset().height);
                    let target = (LYRIC_CENTER_PAD
                        + index as f32 * LYRIC_LINE_HEIGHT
                        + LYRIC_LINE_HEIGHT / 2.0
                        - viewport / 2.0)
                        .clamp(0.0, max_offset);
                    let current = -f32::from(lyrics_scroll.offset().y);
                    if (current - target).abs() > 0.5 {
                        lyrics_scroll.set_offset(point(px(0.0), px(-target)));
                        changed = true;
                    }
                }
            }
        }

        changed
    }

    fn toggle_play(&mut self) {
        if self.main.snapshot().transport.playing {
            self.main.pause();
            return;
        }

        // A finished take is waiting for review: the transport previews it.
        if self.main.snapshot().take.pending.is_some() {
            self.main.play();
            return;
        }

        // Pausing keeps the take open. Resuming replays a short run-up but
        // keeps the earlier recording, then records again from the line start.
        if self.main.snapshot().take.recording {
            if !self.resume_recording_take() {
                self.main.play();
            }
            return;
        }

        if self.main.snapshot().microphone.available {
            // Starting a take also starts playback, so the dry vocal and the
            // accompaniment share the same playhead. Wait for the scoring plan
            // when the song has lyrics and a guide; otherwise the first line
            // would be sung before the engine knows its line boundaries.
            if self.main.snapshot().pitch.reference_is_guide
                && !self.sing_stage.lyrics().is_empty()
                && !self.main.snapshot().score.ready
            {
                self.status_line.info("正在准备评分…".to_string());
                return;
            }
            self.start_recording();
            return;
        }

        self.rewind_to_resume_line();
        if self.main.player().is_none() {
            self.status_line.error("音频还没有加载".to_string());
            return;
        }
        self.main.play();
        self.status_line
            .info("未检测到麦克风，本次只播放不录音".to_string());
    }

    fn seek_to(&mut self, position_ms: u64) {
        if self.main.player().is_none() {
            return;
        }
        self.main.seek(position_ms);
        self.prepare_pitch_for_seek(position_ms);
    }

    fn seek_by(&mut self, delta_ms: i64) {
        if self.main.player().is_none() {
            return;
        }
        let duration = self.main.duration_ms();
        if duration == 0 {
            return;
        }
        let target = (self.main.position_ms() as i64 + delta_ms).clamp(0, duration as i64);
        self.main.seek(target as u64);
        self.prepare_pitch_for_seek(target as u64);
    }

    fn set_gain(&mut self, channel: GainChannel, value: f32) {
        self.audio_prefs.set_gain(channel, value);
        self.main.set_gains(self.audio_prefs.intended_gains());
    }

    fn set_review_gain(&mut self, channel: ReviewChannel, value: f32) {
        self.audio_prefs.set_review_gain(channel, value);
        let (backing, vocal) = self.audio_prefs.review_gains(self.main.snapshot());
        if let Some(player) = self.main.player() {
            player.set_review_gains(backing, vocal);
        }
    }

    fn toggle_guide(&mut self) {
        self.audio_prefs.toggle_guide();
        self.main.set_gains(self.audio_prefs.intended_gains());
    }

    /// A take that has not been written to disk yet. Saving is always an
    /// explicit action, so navigation and window close must ask first.
    fn has_unsaved_take(&self) -> bool {
        !self.main.snapshot().take.saving
            && (self.main.snapshot().take.recording || self.main.snapshot().take.pending.is_some())
    }

    // ─── Overlay host ────────────────────────────────────────────────

    /// Opens an overlay, clearing the payload of any menu-group peer the host
    /// is about to evict so existence bits and payloads never disagree.
    fn open_overlay(&mut self, id: OverlayId) {
        if id.is_menu_group() {
            for peer in [
                OverlayId::Mixer,
                OverlayId::Queue,
                OverlayId::SongMenu,
                OverlayId::SingMenu,
            ] {
                if peer != id {
                    self.clear_overlay_payload(peer);
                }
            }
        }
        self.overlays.open(id);
    }

    fn close_overlay(&mut self, id: OverlayId) {
        self.clear_overlay_payload(id);
        self.overlays.close(id);
    }

    /// Esc closes the most recently opened overlay. The save prompt and the
    /// rename overlays are cancel-only: `cancel_save_prompt` never discards
    /// the take, and the rename cancels leave the current screen in place.
    fn close_top_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.overlays.top() else {
            return;
        };
        match id {
            OverlayId::SavePrompt => self.cancel_save_prompt(cx),
            OverlayId::PlaylistRename => self.cancel_rename_playlist(cx),
            OverlayId::RecordingRename => self.cancel_rename(cx),
            _ => self.close_overlay(id),
        }
        cx.notify();
    }

    fn toggle_overlay(&mut self, id: OverlayId) {
        if self.overlays.is_open(id) {
            self.close_overlay(id);
        } else {
            self.open_overlay(id);
        }
    }

    /// Navigation cleanup: closes every transient overlay and returns the
    /// save prompt untouched. `resolve_save_prompt` is the only closer for it.
    fn dismiss_transient_overlays(&mut self) {
        let closed = self.overlays.dismiss_transient();
        for id in closed {
            self.clear_overlay_payload(id);
        }
    }

    fn clear_overlay_payload(&mut self, id: OverlayId) {
        match id {
            OverlayId::Mixer | OverlayId::SingMenu | OverlayId::AudioSettings => {}
            OverlayId::Queue => self.browser.queue_open = false,
            OverlayId::SongMenu => self.browser.song_menu = None,
            OverlayId::LeaderboardRecordings => self.leaderboard_recordings = None,
            OverlayId::PlaylistRename => {
                self.browser.rename_playlist_id = None;
                self.browser.rename_playlist_input = None;
                self.browser.rename_playlist_focus_pending = false;
            }
            OverlayId::RecordingRename => self.works_panel.clear_rename_payload(),
            OverlayId::SavePrompt => self.save_prompt = None,
        }
    }

    fn prompt_leave(&mut self, target: PendingLeave, cx: &mut Context<Self>) {
        self.save_prompt = Some(target);
        self.open_overlay(OverlayId::SavePrompt);
        cx.notify();
    }

    /// Window close hook. Returning `false` keeps the window open while the
    /// save prompt is shown.
    pub fn request_exit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::Exit, cx);
            false
        } else {
            true
        }
    }

    // ─── Events ──────────────────────────────────────────────────────

    /// Applies one library snapshot and rebuilds only the derived views its
    /// change class requires. Keeping the decision here, backed by
    /// [`Catalog::apply_library`], stops the 500 ms analysis poll from
    /// re-sorting the library and re-scoring the leaderboard for a percent tick.
    fn apply_library_snapshot(&mut self, view: LibraryView) -> bool {
        let change = self.catalog.apply_library(view);
        if !change.needs_reconcile() {
            return false;
        }
        if change.needs_library_rows(self.browser.library_tab == LibraryTab::Ready) {
            self.rebuild_library_rows();
        }
        self.reconcile_selection();
        if change.needs_leaderboard_rows() {
            self.rebuild_leaderboard_rows();
        }
        true
    }

    /// Applies one worker event. Returns `true` when the view needs a repaint.
    fn handle_event(&mut self, event: BackendEvent) -> bool {
        match event {
            BackendEvent::SetupProgress(progress) => {
                self.setup_panel.apply_progress(progress);
                true
            }
            BackendEvent::SetupDone(result) => {
                if self.setup_panel.apply_done(result) {
                    self.ready = true;
                    self.analyzer = AnalyzerState::Ready;
                    self.start_library_poller();
                    self.request_audio_settings();
                }
                true
            }
            BackendEvent::Library(result) => match result {
                Ok(view) => self.apply_library_snapshot(view),
                Err(error) => self.report(error),
            },
            BackendEvent::FolderPicked(path) => {
                self.browser.picking_folder = false;
                if let Some(path) = path {
                    self.add_library_folder(path);
                }
                true
            }
            BackendEvent::ScanStarted(result) => {
                self.browser.scanning_request = false;
                match result {
                    Ok(()) => {
                        self.status_line.clear();
                        self.wake_library_poller();
                    }
                    Err(error) => {
                        self.status_line.error(error);
                    }
                }
                true
            }
            BackendEvent::Enqueued(result) => {
                self.browser.enqueuing = false;
                match result {
                    Ok(()) => self.wake_library_poller(),
                    Err(error) => {
                        self.status_line.error(error);
                    }
                }
                true
            }
            BackendEvent::Request(event) => {
                let Some(payload) = self.requests.accept(event) else {
                    return false;
                };
                self.apply_request(payload)
            }
            BackendEvent::RecordingDeleted(result) => {
                match result {
                    Ok(id) => {
                        if self.works_panel.now() == Some(id.as_str()) {
                            self.stop_works();
                        }
                        self.recordings_store.retain_after_delete(&id);
                        self.status_line.info("作品已删除".to_string());
                    }
                    Err(error) => {
                        self.status_line.error(error);
                    }
                }
                true
            }
            BackendEvent::RecordingExported(result) => {
                match result {
                    Ok(path) => {
                        self.status_line.info(format!("已导出到 {path}"));
                    }
                    Err(error) => {
                        self.status_line.error(error);
                    }
                }
                true
            }
            BackendEvent::RecordingRenamed(result) => {
                match result {
                    Ok((id, title)) => {
                        self.recordings_store.rename(&id, title);
                        self.status_line.info("作品已重命名".to_string());
                    }
                    Err(error) => {
                        self.status_line.error(error);
                    }
                }
                true
            }
            BackendEvent::CacheCleared { kind, result } => self.apply_cache_cleared(kind, result),
            BackendEvent::RemixReady { recording, source } => {
                let source = match source {
                    Ok(source) => source,
                    Err(error) => {
                        self.status_line.error(error.message());
                        return true;
                    }
                };
                let paths = match source.paths {
                    Ok(paths) => paths,
                    Err(error) => {
                        self.status_line.error(format!("读取歌曲音轨失败：{error}"));
                        return true;
                    }
                };
                self.audio_prefs
                    .set_review_gain(ReviewChannel::Backing, 1.0);
                self.audio_prefs.set_review_gain(ReviewChannel::Vocal, 1.0);
                let (backing, vocal) = self.audio_prefs.review_gains(self.main.snapshot());
                {
                    let Some(player) = self.main.ensure_player(self.audio_prefs.settings()) else {
                        return true;
                    };
                    player.set_review_gains(backing, vocal);
                    let review = review_load_from(
                        &source.record,
                        source.vocal_path,
                        &paths,
                        kba_bridge::recordings_dir(),
                    );
                    player.load_review(review);
                }
                self.stop_works();
                self.main.set_song_id(Some(recording.song_id.clone()));
                self.main.set_preview(false);
                self.main.clear_snapshot();
                self.catalog.select(recording.song_id.clone());
                self.sing_stage.clear_lyrics();
                self.sing_stage.reset_lyrics_scroll();
                self.sing_stage.clear_graph();
                self.request_lyrics(recording.song_id.clone());
                self.works_panel.set_remix_work(recording);
                self.screen = Screen::Remix;
                true
            }
        }
    }

    /// Routes an accepted request result to the resource it belongs to.
    fn apply_request(&mut self, payload: RequestPayload) -> bool {
        match payload {
            RequestPayload::AudioPaths { song_id, result } => {
                if self.catalog.selected_id() != Some(song_id.as_str()) {
                    return false;
                }
                match result {
                    Ok(paths) => {
                        self.sing_stage.set_audio(paths);
                        if self.screen == Screen::Sing
                            && let Some(paths) = self.sing_stage.audio().cloned()
                        {
                            self.ensure_player(&paths);
                        }
                    }
                    Err(error) => {
                        self.sing_stage.set_audio_error(error.clone());
                        self.status_line.error(format!("读取音轨失败：{error}"));
                    }
                }
                true
            }
            RequestPayload::Lyrics {
                scope,
                song_id,
                result,
            } => self.apply_lyrics(scope, song_id, result),
            RequestPayload::Recordings(result) => {
                match result {
                    Ok(recordings) => {
                        self.recordings_store.apply_recordings(recordings);
                        let now_missing = self
                            .works_panel
                            .now()
                            .is_some_and(|now| !self.recordings_store.contains(now));
                        if now_missing {
                            self.stop_works();
                        }
                        self.rebuild_leaderboard_rows();
                    }
                    Err(error) => {
                        self.status_line.error(format!("读取作品失败：{error}"));
                    }
                }
                true
            }
            RequestPayload::Profiles(result) => {
                match result {
                    Ok(profiles) => {
                        self.recordings_store.apply_profiles(profiles);
                        self.rebuild_leaderboard_rows();
                    }
                    Err(error) => {
                        self.status_line.error(format!("读取成绩失败：{error}"));
                    }
                }
                true
            }
            RequestPayload::Playlists(result) => {
                match result {
                    Ok(playlists) => {
                        self.catalog.set_playlists(playlists);
                        if self.browser.selected_playlist.as_deref().is_some_and(|id| {
                            !self
                                .catalog
                                .playlists()
                                .iter()
                                .any(|playlist| playlist.id == id)
                        }) {
                            self.browser.selected_playlist = None;
                            self.close_overlay(OverlayId::PlaylistRename);
                        }
                        if self.browser.playlist_rename_pending {
                            self.browser.playlist_rename_pending = false;
                            self.status_line.info("歌单已重命名".to_string());
                        }
                        self.rebuild_library_rows();
                    }
                    Err(error) => {
                        self.browser.playlist_rename_pending = false;
                        self.status_line.error(format!("读取播放列表失败：{error}"));
                    }
                }
                true
            }
            RequestPayload::AudioSettings(settings) => {
                if !self.requests.audio_settings_loaded() {
                    self.audio_prefs.apply_loaded(settings);
                    self.requests.mark_audio_settings_loaded();
                    self.apply_audio_settings();
                }
                true
            }
            RequestPayload::InputDevices(devices) => {
                self.input_devices = devices;
                true
            }
            RequestPayload::CacheStats(stats) => {
                self.cache_stats = Some(stats);
                true
            }
        }
    }

    /// Applies lyrics to the scope that requested them. Sing and works results
    /// also require the matching song to still be selected.
    fn apply_lyrics(
        &mut self,
        scope: LyricsScope,
        song_id: String,
        result: Result<Vec<LyricSegment>, String>,
    ) -> bool {
        match scope {
            LyricsScope::Sing => {
                if self.catalog.selected_id() != Some(song_id.as_str()) {
                    return false;
                }
                match result {
                    Ok(lyrics) => {
                        self.sing_stage.set_lyrics(song_id, lyrics);
                    }
                    Err(error) => {
                        self.sing_stage.set_lyrics(song_id, Vec::new());
                        self.status_line.error(format!("读取歌词失败：{error}"));
                    }
                }
                true
            }
            LyricsScope::Library => {
                match result {
                    Ok(lyrics) => {
                        self.browser.library_lyrics = lyrics;
                        self.browser.library_lyrics_for = Some(song_id);
                    }
                    Err(error) => {
                        self.browser.library_lyrics.clear();
                        self.browser.library_lyrics_for = Some(song_id);
                        self.status_line.error(format!("读取歌词失败：{error}"));
                    }
                }
                true
            }
            LyricsScope::Works => {
                let active_song = self
                    .works_panel
                    .now()
                    .and_then(|id| self.recordings_store.find(id))
                    .map(|item| item.song_id.clone());
                if active_song.as_deref() != Some(song_id.as_str()) {
                    return false;
                }
                match result {
                    Ok(lyrics) => {
                        self.works_panel.set_lyrics(song_id, lyrics);
                    }
                    Err(error) => {
                        self.works_panel.set_lyrics(song_id, Vec::new());
                        self.status_line.error(format!("读取作品歌词失败：{error}"));
                    }
                }
                true
            }
        }
    }

    fn report(&mut self, error: String) -> bool {
        self.status_line.error(error)
    }

    fn select_song(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.catalog.select(id.clone()) {
            return;
        }
        let key_shift = self.audio_prefs.reset_key_shift(self.main.snapshot());
        if let Some(player) = self.main.player() {
            player.set_key_shift(key_shift);
        }
        self.sing_stage.clear_audio();
        self.requests.clear(Resource::AudioPaths);
        self.sing_stage.clear_lyrics();
        self.sing_stage.reset_lyrics_scroll();
        self.sing_stage.clear_graph();
        self.sing_stage.clear_reference();

        self.sing_stage.set_lyrics_hold_until(None);
        self.seek_hover = None;
        if !self.main.is_playing() {
            self.main.clear_snapshot();
        }
        self.request_lyrics(id.clone());

        let should_load = self
            .catalog
            .selected_song()
            .is_some_and(|song| song.status == SongStatus::Ready);
        if should_load {
            self.request_audio_paths(id);
        }
        cx.notify();
    }

    fn go_sing(&mut self, cx: &mut Context<Self>) {
        let Some(song) = self.catalog.selected_song() else {
            self.status_line.error("先选择一首可唱歌曲".to_string());
            cx.notify();
            return;
        };
        if song.status != SongStatus::Ready {
            self.status_line
                .error("这首歌还没有分析完成，完成后才能进入演唱。".to_string());
            cx.notify();
            return;
        }

        let id = song.id.clone();
        self.stop_works();
        self.screen = Screen::Sing;
        self.dismiss_transient_overlays();
        self.sing_stage.clear_graph();
        self.request_profiles();
        self.request_recordings();
        self.status_line.clear();
        if self.sing_stage.audio().is_none()
            && !self.requests.is_loading(Resource::AudioPaths)
            && self.sing_stage.audio_error().is_none()
        {
            self.request_audio_paths(id);
        }
        if let Some(paths) = self.sing_stage.audio().cloned() {
            self.ensure_player(&paths);
        }
        cx.notify();
    }

    fn enter_song(&mut self, id: String, cx: &mut Context<Self>) {
        self.select_song(id, cx);
        self.go_sing(cx);
    }

    fn go_library(&mut self, cx: &mut Context<Self>) {
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::Library, cx);
            return;
        }
        self.leave_library(self.main.snapshot().transport.playing, cx);
    }

    fn leave_library(&mut self, keep_playback: bool, cx: &mut Context<Self>) {
        self.screen = Screen::Library;
        self.dismiss_transient_overlays();
        if keep_playback
            && self.main.snapshot().transport.playing
            && let Some(id) = self.main.song_id().map(str::to_string)
        {
            self.browser.library_card_open = true;
            self.browser.library_playback_song = Some(id.clone());
            self.request_library_lyrics(id);
        }
        cx.notify();
    }

    fn go_sing_picker(&mut self, cx: &mut Context<Self>) {
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::SingPicker, cx);
            return;
        }
        self.leave_sing_picker(cx);
    }

    fn leave_sing_picker(&mut self, cx: &mut Context<Self>) {
        self.browser.library_card_open = false;
        self.browser.library_playback_song = None;
        self.screen = Screen::SingPicker;
        self.dismiss_transient_overlays();
        cx.notify();
    }

    fn go_leaderboard(&mut self, cx: &mut Context<Self>) {
        if self.screen == Screen::Leaderboard {
            self.request_profiles();
            self.request_recordings();
            cx.notify();
            return;
        }
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::Leaderboard, cx);
            return;
        }
        if self.screen == Screen::Library {
            if let Some(id) = self.catalog.selected_id().map(str::to_string) {
                self.leaderboard_panel.leaderboard_song = Some(id);
            }
        } else if self.leaderboard_panel.leaderboard_song.is_none() {
            self.leaderboard_panel.leaderboard_song =
                self.catalog.selected_id().map(str::to_string);
        }
        self.leave_leaderboard(cx);
    }

    fn leave_leaderboard(&mut self, cx: &mut Context<Self>) {
        self.browser.library_card_open = false;
        self.browser.library_playback_song = None;
        self.screen = Screen::Leaderboard;
        self.dismiss_transient_overlays();
        if self.leaderboard_panel.leaderboard_song.is_none() {
            self.leaderboard_panel.leaderboard_song =
                self.catalog.selected_id().map(str::to_string);
        }
        self.request_profiles();
        self.request_recordings();
        self.rebuild_leaderboard_rows();
        cx.notify();
    }

    fn go_works(&mut self, cx: &mut Context<Self>) {
        self.works_panel.clear_focus();
        self.works_panel.set_back_to_leaderboard(false);
        if self.screen == Screen::Works {
            self.request_recordings();
            cx.notify();
            return;
        }
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::Works, cx);
            return;
        }
        self.leave_works(cx);
    }

    fn leave_works(&mut self, cx: &mut Context<Self>) {
        if self.screen == Screen::Remix {
            self.works_panel.clear_remix_work();
        }
        self.browser.library_card_open = false;
        self.browser.library_playback_song = None;
        self.screen = Screen::Works;
        self.dismiss_transient_overlays();
        self.works_panel.clear_focus();
        self.works_panel.reset_list_scroll();
        self.works_panel.set_back_to_leaderboard(false);
        self.request_recordings();
        cx.notify();
    }

    fn go_settings(&mut self, cx: &mut Context<Self>) {
        if self.screen == Screen::Settings {
            cx.notify();
            return;
        }
        if self.has_unsaved_take() {
            self.prompt_leave(PendingLeave::Settings, cx);
            return;
        }
        self.leave_settings(cx);
    }

    fn leave_settings(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::Settings;
        self.dismiss_transient_overlays();
        self.cache_confirm = None;
        self.request_audio_settings();
        self.request_input_devices();
        self.request_cache_stats();
        cx.notify();
    }

    fn request_recordings(&mut self) {
        let Some(ticket) = self.requests.recordings() else {
            return;
        };
        requests::spawn(self.events.clone(), ticket, || {
            RequestPayload::Recordings(Ok(kba_bridge::recordings()))
        });
    }

    fn request_profiles(&mut self) {
        let Some(ticket) = self.requests.profiles() else {
            return;
        };
        requests::spawn(self.events.clone(), ticket, || {
            RequestPayload::Profiles(kba_bridge::ensure_profile())
        });
    }

    fn request_playlists(&mut self) {
        let Some(ticket) = self.requests.playlists() else {
            return;
        };
        requests::spawn(self.events.clone(), ticket, || {
            RequestPayload::Playlists(kba_bridge::playlists())
        });
    }

    fn request_audio_settings(&mut self) {
        let Some(ticket) = self.requests.audio_settings() else {
            return;
        };
        requests::spawn(self.events.clone(), ticket, || {
            RequestPayload::AudioSettings(kba_bridge::audio_settings())
        });
    }

    fn request_input_devices(&mut self) {
        let Some(ticket) = self.requests.input_devices() else {
            return;
        };
        requests::spawn(self.events.clone(), ticket, || {
            RequestPayload::InputDevices(Player::input_devices())
        });
    }

    fn toggle_player_card(&mut self, target: PlaybackTarget) {
        match target {
            PlaybackTarget::Sing => self.toggle_play(),
            PlaybackTarget::Library => self.toggle_library_playback(),
            PlaybackTarget::Works => self.toggle_works_play(),
        }
    }

    fn seek_player_card_by(&mut self, target: PlaybackTarget, delta_ms: i64) {
        match target {
            PlaybackTarget::Sing | PlaybackTarget::Library => self.seek_by(delta_ms),
            PlaybackTarget::Works => self.seek_works(delta_ms),
        }
    }

    fn close_player_card(&mut self, target: PlaybackTarget) {
        match target {
            PlaybackTarget::Sing => {}
            PlaybackTarget::Library => self.close_library_player(),
            PlaybackTarget::Works => self.stop_works(),
        }
    }

    fn reconcile_selection(&mut self) {
        if self.catalog.reconcile_selection() {
            self.sing_stage.clear_audio();
            self.requests.clear(Resource::AudioPaths);
        }

        if self.screen == Screen::Sing
            && !self
                .catalog
                .selected_song()
                .is_some_and(|song| song.status == SongStatus::Ready)
        {
            self.screen = Screen::SingPicker;
        }

        let ready_id = self
            .catalog
            .selected_song()
            .filter(|song| song.status == SongStatus::Ready)
            .map(|song| song.id.clone());
        if let Some(id) = ready_id
            && self.sing_stage.audio().is_none()
            && !self.requests.is_loading(Resource::AudioPaths)
            && self.sing_stage.audio_error().is_none()
        {
            self.request_audio_paths(id);
        }
    }

    // ─── Rendering ───────────────────────────────────────────────────

    fn render_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let singing = self
            .catalog
            .selected_song()
            .is_some_and(|song| song.status == SongStatus::Ready);

        let content = match self.screen {
            Screen::SingPicker => self.render_sing_picker(cx),
            Screen::Sing if singing => self.render_sing(cx),
            Screen::Sing => self.render_sing_picker(cx),
            Screen::Leaderboard => self.render_leaderboard(cx),
            Screen::Works => self.render_works(window, cx),
            Screen::Remix => self.render_remix(cx),
            Screen::Settings => self.render_settings(cx),
            Screen::Library => self.render_library(window, cx),
        };

        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme.background))
            .text_color(rgb(theme.text))
            .font_family("Microsoft YaHei UI");
        if !(self.screen == Screen::Sing && singing) {
            root = root.child(self.render_header(cx));
        }
        root = root.child(content);
        if self.screen == Screen::Works && self.works_panel.now().is_some() {
            root = root.child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .right(px(12.0))
                    .bottom(px(12.0))
                    .occlude()
                    .child(self.render_works_transport(cx)),
            );
        }
        if !(self.screen == Screen::Sing && singing)
            && let Some(status) = self.status_line.message()
        {
            root = root.child(self.render_status_toast(status));
        }
        // Fixed paint order, low to high: Queue < SongMenu < SingMenu <
        // LeaderboardRecordings < AudioSettings < PlaylistRename <
        // RecordingRename < SavePrompt. The mixer is painted inside the Sing
        // content (lowest) and is therefore not repeated here.
        if self.screen == Screen::Library && self.overlays.is_open(OverlayId::Queue) {
            root = root.child(self.render_queue_panel(cx));
        }
        if matches!(self.screen, Screen::Library | Screen::SingPicker)
            && self.overlays.is_open(OverlayId::SongMenu)
            && let Some(menu) = self.render_song_menu(window, cx)
        {
            root = root.child(menu);
        }
        if self.overlays.is_open(OverlayId::SingMenu)
            && (self.screen == Screen::Remix || (self.screen == Screen::Sing && singing))
        {
            root = root.child(self.render_sing_menu(cx));
        }
        if self.overlays.is_open(OverlayId::LeaderboardRecordings)
            && self.screen == Screen::Leaderboard
        {
            root = root.child(self.render_leaderboard_recordings(cx));
        }
        if self.overlays.is_open(OverlayId::AudioSettings) {
            root = root.child(self.render_audio_settings(cx));
        }
        if self.overlays.is_open(OverlayId::PlaylistRename) {
            root = root.child(self.render_playlist_rename_overlay(cx));
        }
        if self.overlays.is_open(OverlayId::RecordingRename) {
            root = root.child(self.render_recording_rename_overlay(cx));
        }
        if self.overlays.is_open(OverlayId::SavePrompt) {
            root = root.child(self.render_save_prompt(cx));
        }
        root.into_any_element()
    }

    fn render_status_toast(&self, status: &str) -> AnyElement {
        div()
            .absolute()
            .top(px(72.0))
            .left(px(0.0))
            .right(px(0.0))
            .flex()
            .justify_center()
            .px(px(24.0))
            .child(self.render_status_pill(status))
            .into_any_element()
    }

    fn render_status_pill(&self, status: &str) -> AnyElement {
        let theme = self.theme;

        div()
            .max_w(px(620.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(10.0))
            .rounded(px(999.0))
            .bg(rgb(theme.surface_raised))
            .border_1()
            .border_color(rgb(theme.accent))
            .text_sm()
            .text_color(rgb(theme.text))
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .flex_shrink_0()
                    .rounded(px(999.0))
                    .bg(rgb(theme.accent)),
            )
            .child(div().truncate().child(status.to_string()))
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(56.0))
            .px(px(20.0))
            .bg(rgb(theme.surface))
            .border_b_1()
            .border_color(rgb(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(24.0))
                    .child(brand_wordmark(theme, 21.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(18.0))
                            .text_sm()
                            .child(nav_tab(
                                "nav-library",
                                "曲库",
                                self.screen == Screen::Library,
                                theme,
                                cx,
                                |view, cx| view.go_library(cx),
                            ))
                            .child(nav_tab(
                                "nav-sing",
                                "演唱",
                                matches!(
                                    self.screen,
                                    Screen::SingPicker | Screen::Sing | Screen::Leaderboard
                                ),
                                theme,
                                cx,
                                |view, cx| view.go_sing_picker(cx),
                            ))
                            .child(nav_tab(
                                "nav-works",
                                "作品",
                                matches!(self.screen, Screen::Works | Screen::Remix),
                                theme,
                                cx,
                                |view, cx| view.go_works(cx),
                            )),
                    ),
            )
            .child(div().flex_1())
            .child(button(
                theme,
                ButtonSpec::label("nav-settings", ButtonKind::Settings, "设置")
                    .active(self.screen == Screen::Settings),
                cx,
                |view, cx| view.go_settings(cx),
            ))
            .into_any_element()
    }

    fn render_list_scrollbar(&self, handle: ScrollHandle, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let entity = cx.entity();
        let dragging = self.browser.scroll_drag.is_some();

        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let viewport = handle.bounds();
                let viewport_height = f32::from(viewport.size.height);
                let max_offset = f32::from(handle.max_offset().height);
                if viewport_height <= 0.0 || max_offset <= 0.5 {
                    return;
                }

                let content_height = viewport_height + max_offset;
                let thumb_height = (viewport_height * viewport_height / content_height)
                    .clamp(36.0_f32.min(viewport_height), viewport_height);
                let travel = (viewport_height - thumb_height).max(1.0);
                let scrolled = (-f32::from(handle.offset().y)).clamp(0.0, max_offset);
                let thumb_top = scrolled / max_offset * travel;

                let overlay_top = f32::from(bounds.origin.y);
                let overlay_right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);

                window.paint_quad(quad(
                    Bounds::new(
                        point(px(overlay_right - 9.0), px(overlay_top + 2.0)),
                        size(px(4.0), px((viewport_height - 4.0).max(0.0))),
                    ),
                    px(2.0),
                    rgba((theme.muted << 8) | 0x1c),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));

                let thumb_bounds = Bounds::new(
                    point(px(overlay_right - 10.0), px(overlay_top + thumb_top)),
                    size(px(6.0), px(thumb_height)),
                );
                window.paint_quad(quad(
                    thumb_bounds,
                    px(3.0),
                    rgba((theme.muted << 8) | if dragging { 0xd8 } else { 0x9c }),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));

                let thumb_top = f32::from(thumb_bounds.origin.y);
                let entity_down = entity.clone();
                let handle_down = handle.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, _, _, cx| {
                    if ev.button != MouseButton::Left {
                        return;
                    }
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    if x < overlay_right - 16.0 || x > overlay_right {
                        return;
                    }
                    if y < overlay_top || y > overlay_top + viewport_height {
                        return;
                    }

                    let on_thumb = y >= thumb_top && y <= thumb_top + thumb_height;
                    let grab = if on_thumb {
                        y - thumb_top
                    } else {
                        thumb_height / 2.0
                    };
                    let target = (y - overlay_top - grab).clamp(0.0, travel);
                    let offset = -(target / travel * max_offset);
                    handle_down.set_offset(point(px(0.0), px(offset)));
                    entity_down.update(cx, |this, _| {
                        this.browser.scroll_drag = Some(ScrollDrag {
                            grab,
                            track_top: overlay_top,
                            travel,
                            max_offset,
                        });
                    });
                    cx.notify(entity_down.entity_id());
                });

                let entity_move = entity.clone();
                let handle_move = handle.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, _, _, cx| {
                    if !ev.dragging() {
                        return;
                    }
                    let Some(drag) = entity_move.read(cx).browser.scroll_drag else {
                        return;
                    };
                    let pointer_y = f32::from(ev.position.y) - drag.track_top;
                    let local = (pointer_y - drag.grab).clamp(0.0, drag.travel);
                    let offset = -(local / drag.travel * drag.max_offset);
                    handle_move.set_offset(point(px(0.0), px(offset)));
                    cx.notify(entity_move.entity_id());
                });

                let entity_up = entity.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                    let was_dragging =
                        entity_up.update(cx, |this, _| this.browser.scroll_drag.take().is_some());
                    if was_dragging {
                        cx.notify(entity_up.entity_id());
                    }
                });
            },
        )
        .absolute()
        .top(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .w(px(16.0))
        .into_any_element()
    }

    /// Shared layout for playing a song or a saved work. Keeping the card in
    /// one place lets other pages (for example the library) reuse it later
    /// with their own [`PlaybackTarget`] and state.
    fn render_player_card(&self, card: PlayerCard<'_>, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let PlayerCard {
            target,
            title,
            subtitle,
            cover,
            position_ms,
            duration_ms,
            playing,
            ready,
            lyrics,
            lyrics_position_ms,
            lyrics_loading,
            status,
        } = card;
        let key = target.key();
        let status_color = if status.starts_with("播放出错") {
            theme.danger
        } else if playing {
            theme.accent
        } else {
            theme.muted
        };
        let (lyric_text, lyric_active) =
            player_lyric_text(lyrics, lyrics_position_ms, lyrics_loading);

        let stop_id = SharedString::from(format!("player-{key}-stop"));
        let back_id = SharedString::from(format!("player-{key}-back"));
        let play_id = SharedString::from(format!("player-{key}-play"));
        let forward_id = SharedString::from(format!("player-{key}-forward"));
        let loop_id = SharedString::from(format!("player-{key}-loop"));
        let loop_icon = loop_mode_icon(self.browser.queue.loop_mode(), theme.text);

        let play_icon: AnyElement = if playing {
            ui::player_pause_icon()
        } else {
            div().text_lg().child("▶").into_any_element()
        };
        let close_icon = div().text_sm().child("✕").into_any_element();
        let (back_icon, forward_icon) = if target == PlaybackTarget::Library {
            (ui::player_track_icon("◀◀"), ui::player_track_icon("▶▶"))
        } else {
            (ui::player_step_icon("↺"), ui::player_step_icon("↻"))
        };
        let (back_enabled, forward_enabled) = if target == PlaybackTarget::Library {
            (
                ready && self.can_play_queue_previous(),
                ready && self.can_play_queue_next(),
            )
        } else {
            (ready, ready)
        };

        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .w_full()
            .p(px(10.0))
            .rounded(px(12.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(if playing { theme.accent } else { theme.border }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .flex_none()
                            .w(px(214.0))
                            .child(player_cover(theme, cover))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .truncate()
                                            .child(title.to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme.muted))
                                            .truncate()
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_grow()
                            .flex_shrink()
                            .min_w(px(0.0))
                            .text_center()
                            .whitespace_normal()
                            .line_clamp(2)
                            .line_height(px(22.0))
                            .text_lg()
                            .text_color(rgb(if lyric_active {
                                theme.accent
                            } else {
                                theme.muted
                            }))
                            .child(lyric_text),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_none()
                            .w(px(214.0))
                            .gap(px(8.0))
                            .child(
                                div()
                                    .max_w(px(180.0))
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(theme.surface_raised))
                                    .text_xs()
                                    .text_color(rgb(status_color))
                                    .truncate()
                                    .child(status),
                            )
                            .child(button(
                                theme,
                                ButtonSpec::icon(stop_id, ButtonKind::Circle, close_icon)
                                    .diameter(26.0),
                                cx,
                                move |view, _| view.close_player_card(target),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        theme,
                        ButtonSpec::icon(back_id, ButtonKind::Circle, back_icon)
                            .enabled(back_enabled)
                            .diameter(30.0),
                        cx,
                        move |view, cx| match target {
                            PlaybackTarget::Library => view.play_library_previous(cx),
                            _ => view.seek_player_card_by(target, -10_000),
                        },
                    ))
                    .child(button(
                        theme,
                        ButtonSpec::icon(play_id, ButtonKind::Circle, play_icon)
                            .primary()
                            .enabled(ready)
                            .diameter(34.0),
                        cx,
                        move |view, _| view.toggle_player_card(target),
                    ))
                    .child(button(
                        theme,
                        ButtonSpec::icon(forward_id, ButtonKind::Circle, forward_icon)
                            .enabled(forward_enabled)
                            .diameter(30.0),
                        cx,
                        move |view, cx| match target {
                            PlaybackTarget::Library => view.play_library_next(cx),
                            _ => view.seek_player_card_by(target, 10_000),
                        },
                    ))
                    .when(target == PlaybackTarget::Library, |this| {
                        this.child(button(
                            theme,
                            ButtonSpec::icon(loop_id, ButtonKind::Circle, loop_icon).diameter(28.0),
                            cx,
                            |view, cx| view.cycle_loop_mode(cx),
                        ))
                    })
                    .child(
                        div()
                            .w(px(44.0))
                            .flex_shrink_0()
                            .pl(px(6.0))
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child(format_duration(position_ms)),
                    )
                    .child(self.render_seek_bar(target, cx))
                    .child(
                        div()
                            .w(px(44.0))
                            .flex_shrink_0()
                            .text_right()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child(format_duration(duration_ms)),
                    ),
            )
            .into_any_element()
    }

    fn render_seek_bar(&self, target: PlaybackTarget, cx: &mut Context<Self>) -> AnyElement {
        let (duration, position, offset) = match target {
            PlaybackTarget::Sing => {
                if let Some(take) = self.main.snapshot().take.pending.as_ref() {
                    (
                        take.preview_end_ms.saturating_sub(take.preview_start_ms),
                        self.main
                            .snapshot()
                            .transport
                            .position_ms
                            .saturating_sub(take.preview_start_ms),
                        take.preview_start_ms,
                    )
                } else {
                    (
                        self.main.snapshot().transport.duration_ms,
                        self.main.snapshot().transport.position_ms,
                        0,
                    )
                }
            }
            PlaybackTarget::Library => {
                let loaded = self.browser.library_playback_song.as_deref() == self.main.song_id()
                    && self.browser.library_playback_song.is_some();
                if loaded {
                    (
                        self.main.snapshot().transport.duration_ms,
                        self.main.snapshot().transport.position_ms,
                        0,
                    )
                } else {
                    (0, 0, 0)
                }
            }
            PlaybackTarget::Works => (
                self.works_panel.session().snapshot().transport.duration_ms,
                self.works_panel.session().snapshot().transport.position_ms,
                0,
            ),
        };
        let hover = self
            .seek_hover
            .filter(|(hover_target, _)| *hover_target == target)
            .map(|(_, fraction)| fraction);
        seek_bar(self.theme, duration, position, hover, target, offset, cx)
    }
}

impl Drop for RootView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.ready {
            self.render_main(window, cx)
        } else {
            self.setup_panel
                .render_wizard(self.theme, &self.data_dir, cx)
        };
        // Every cover in the shell (library rows, player cards, works) is an
        // `img(PathBuf)`; this one provider bounds them all.
        image_cache(self.cover_cache.clone())
            .size_full()
            .child(content)
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

// ─── Small widgets ───────────────────────────────────────────────────

fn brand_wordmark(theme: Theme, size: f32) -> AnyElement {
    div()
        .flex()
        .items_center()
        .text_size(px(size))
        .font_weight(FontWeight::BOLD)
        .child(div().text_color(rgb(theme.accent)).child("K"))
        .child(div().text_color(rgb(theme.text)).child("吧"))
        .into_any_element()
}

fn nav_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    theme: Theme,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    ui::nav_tab(
        id,
        label,
        active,
        theme,
        cx.listener(move |view, _event, _window, cx| {
            handler(view, cx);
        }),
    )
}

/// Bind a view method to a [`ButtonSpec`] click and render the result.
///
/// This is the only click adapter in the shell: screens describe the button,
/// the helper supplies the [`Context::listener`].
fn button(
    theme: Theme,
    spec: ButtonSpec,
    cx: &Context<RootView>,
    handler: impl Fn(&mut RootView, &mut Context<RootView>) + 'static,
) -> AnyElement {
    spec.on_click(cx.listener(move |view, _event, _window, cx| handler(view, cx)))
        .render(theme)
}

fn seek_bar(
    theme: Theme,
    duration: u64,
    position: u64,
    hover: Option<f32>,
    target: PlaybackTarget,
    offset: u64,
    cx: &Context<RootView>,
) -> AnyElement {
    let entity = cx.entity();
    let fraction = if duration == 0 {
        0.0
    } else {
        (position as f32 / duration as f32).clamp(0.0, 1.0)
    };

    let mut container = div().relative().flex_1().h(px(24.0)).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let left = f32::from(bounds.origin.x) + 2.0;
                let width = (f32::from(bounds.size.width) - 4.0).max(1.0);
                let center_y = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;

                window.paint_quad(quad(
                    Bounds::new(
                        point(px(left), px(center_y - 2.5)),
                        size(px(width), px(5.0)),
                    ),
                    px(2.5),
                    rgba((theme.muted << 8) | 0x33),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));
                window.paint_quad(quad(
                    Bounds::new(
                        point(px(left), px(center_y - 2.5)),
                        size(px(width * fraction), px(5.0)),
                    ),
                    px(2.5),
                    rgb(theme.accent),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));

                let entity_hover = entity.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, _, _, cx| {
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    let inside = duration > 0
                        && x >= left
                        && x <= left + width
                        && y >= center_y - 12.0
                        && y <= center_y + 12.0;
                    let hover_fraction = inside.then(|| ((x - left) / width).clamp(0.0, 1.0));
                    let current = entity_hover
                        .read(cx)
                        .seek_hover
                        .filter(|(hover_target, _)| *hover_target == target)
                        .map(|(_, value)| value);
                    if current != hover_fraction {
                        entity_hover.update(cx, |this, _| {
                            this.seek_hover = hover_fraction.map(|value| (target, value));
                        });
                        cx.notify(entity_hover.entity_id());
                    }
                });

                let entity_click = entity.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, _, _, cx| {
                    if ev.button != MouseButton::Left || duration == 0 {
                        return;
                    }
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    if x < left || x > left + width || y < center_y - 12.0 || y > center_y + 12.0 {
                        return;
                    }
                    let fraction = ((x - left) / width).clamp(0.0, 1.0);
                    let seek_ms = offset.saturating_add((fraction * duration as f32) as u64);
                    entity_click.update(cx, |this, _| match target {
                        PlaybackTarget::Sing | PlaybackTarget::Library => this.seek_to(seek_ms),
                        PlaybackTarget::Works => this.seek_works_to(seek_ms),
                    });
                    cx.notify(entity_click.entity_id());
                });
            },
        )
        .w_full()
        .h_full(),
    );

    if let Some(fraction) = hover
        && duration > 0
    {
        let target_ms = (fraction * duration as f32) as u64;
        container = container.child(
            div()
                .absolute()
                .bottom(px(20.0))
                .left(relative(fraction.clamp(0.06, 0.94)))
                .ml(px(-24.0))
                .w(px(48.0))
                .px(px(4.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(theme.surface_raised))
                .border_1()
                .border_color(rgb(theme.border))
                .text_xs()
                .text_center()
                .text_color(rgb(theme.text))
                .child(format_duration(target_ms)),
        );
    }

    container.into_any_element()
}

fn loop_mode_icon(mode: LoopMode, color: u32) -> AnyElement {
    let icon = |paint: fn(Bounds<gpui::Pixels>, &mut Window, u32)| {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| paint(bounds, window, color),
        )
        .size(px(16.0))
    };

    match mode {
        LoopMode::Sequential => icon(|bounds, window, color| {
            let x = f32::from(bounds.origin.x);
            let y = f32::from(bounds.origin.y);
            for row in 0..3 {
                window.paint_quad(quad(
                    Bounds::new(
                        point(px(x + 1.0), px(y + 3.0 + row as f32 * 4.5)),
                        size(px(7.0), px(1.5)),
                    ),
                    px(0.7),
                    rgb(color),
                    px(0.0),
                    transparent_black(),
                    Default::default(),
                ));
            }

            let mut builder = PathBuilder::stroke(px(1.4));
            builder.move_to(point(px(x + 9.5), px(y + 8.0)));
            builder.line_to(point(px(x + 14.0), px(y + 8.0)));
            builder.move_to(point(px(x + 11.5), px(y + 5.5)));
            builder.line_to(point(px(x + 14.0), px(y + 8.0)));
            builder.line_to(point(px(x + 11.5), px(y + 10.5)));
            if let Ok(path) = builder.build() {
                window.paint_path(path, rgb(color));
            }
        })
        .into_any_element(),
        LoopMode::PlayOnce => div()
            .flex()
            .size(px(16.0))
            .items_center()
            .justify_center()
            .text_lg()
            .text_color(rgb(color))
            .child("1")
            .into_any_element(),
        LoopMode::Single => loop_ring_icon(color, true),
        LoopMode::ListLoop => loop_ring_icon(color, false),
        LoopMode::Shuffle => icon(|bounds, window, color| {
            let x = f32::from(bounds.origin.x);
            let y = f32::from(bounds.origin.y);
            let mut builder = PathBuilder::stroke(px(1.4));
            builder.move_to(point(px(x + 2.0), px(y + 12.0)));
            builder.line_to(point(px(x + 14.0), px(y + 4.0)));
            builder.move_to(point(px(x + 2.0), px(y + 4.0)));
            builder.line_to(point(px(x + 14.0), px(y + 12.0)));
            builder.move_to(point(px(x + 11.0), px(y + 3.4)));
            builder.line_to(point(px(x + 14.0), px(y + 4.0)));
            builder.line_to(point(px(x + 13.4), px(y + 7.0)));
            builder.move_to(point(px(x + 11.0), px(y + 12.6)));
            builder.line_to(point(px(x + 14.0), px(y + 12.0)));
            builder.line_to(point(px(x + 13.4), px(y + 9.0)));
            if let Ok(path) = builder.build() {
                window.paint_path(path, rgb(color));
            }
        })
        .into_any_element(),
    }
}

fn loop_ring_icon(color: u32, show_one: bool) -> AnyElement {
    let ring = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let x = f32::from(bounds.origin.x);
            let y = f32::from(bounds.origin.y);
            let center_x = x + 8.0;
            let center_y = y + 8.0;
            let radius = 5.6;
            let mut builder = PathBuilder::stroke(px(1.4));
            builder.move_to(point(px(center_x), px(center_y - radius)));
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.0),
                false,
                true,
                point(px(center_x + radius), px(center_y)),
            );
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.0),
                false,
                true,
                point(px(center_x), px(center_y + radius)),
            );
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.0),
                false,
                true,
                point(px(center_x - radius), px(center_y)),
            );
            builder.arc_to(
                point(px(radius), px(radius)),
                px(0.0),
                false,
                true,
                point(px(center_x), px(center_y - radius)),
            );
            builder.move_to(point(px(center_x - 2.0), px(center_y - radius + 1.6)));
            builder.line_to(point(px(center_x), px(center_y - radius - 1.0)));
            builder.line_to(point(px(center_x + 2.0), px(center_y - radius + 1.6)));
            if let Ok(path) = builder.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .size_full();

    let mut icon = div().relative().size(px(16.0)).child(ring);
    if show_one {
        icon = icon.child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(color))
                .child("1"),
        );
    }
    icon.into_any_element()
}

fn player_cover(theme: Theme, path: Option<&str>) -> AnyElement {
    let size = 44.0;
    match path {
        Some(path) => div()
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .rounded(px(8.0))
            .overflow_hidden()
            .bg(rgb(theme.surface_raised))
            .child(
                img(PathBuf::from(path))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || player_cover_placeholder(theme)),
            )
            .into_any_element(),
        None => player_cover_placeholder(theme),
    }
}

fn player_cover_placeholder(theme: Theme) -> AnyElement {
    div()
        .w(px(44.0))
        .h(px(44.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(rgb(theme.surface_raised))
        .text_xl()
        .text_color(rgb(theme.accent))
        .child("♪")
        .into_any_element()
}

fn player_lyric_text(lyrics: &[LyricSegment], position_ms: u32, loading: bool) -> (String, bool) {
    if lyrics.is_empty() {
        return (
            if loading {
                "正在加载歌词…".to_string()
            } else {
                "暂无歌词".to_string()
            },
            false,
        );
    }

    match active_lyric_index(lyrics, position_ms) {
        Some(index) => (lyrics[index].text.clone(), true),
        None => (
            lyrics
                .first()
                .map(|line| line.text.clone())
                .unwrap_or_else(|| "♪".to_string()),
            false,
        ),
    }
}

fn progress_bar(theme: Theme, fraction: f32) -> AnyElement {
    ui::progress_bar(theme, fraction)
}
