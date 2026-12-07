//! Settings screen: app settings, audio settings and microphone latency.

use super::super::*;

use crate::requests::Resource;
use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, SharedString, div, px, rgb};
use kba_audio::PlayerStatus;
use kba_core::AnalyzerState;
use kba_ui::button::{ButtonKind, ButtonSpec};
use kba_ui::theme::{Theme, ThemeMode};
use kba_ui::widgets as ui;

use super::kit;

impl RootView {
    fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if self.theme_mode == mode {
            return;
        }
        self.theme_mode = mode;
        self.theme = Theme::for_mode(mode);
        let theme = self.theme;
        for input in [
            self.browser.search_input.as_ref(),
            self.leaderboard_panel.leaderboard_search_input.as_ref(),
            self.browser.playlist_input.as_ref(),
            self.browser.rename_playlist_input.as_ref(),
            self.works_panel.rename_input(),
        ]
        .into_iter()
        .flatten()
        {
            input.update(cx, |input, cx| input.set_theme(theme, cx));
        }

        let settings = kba_bridge::UiSettings {
            theme: mode.as_setting().to_string(),
        };
        std::thread::spawn(move || {
            let _ = kba_bridge::save_ui_settings(&settings);
        });
        cx.notify();
    }

    pub(crate) fn apply_audio_settings(&mut self) {
        self.main.apply_audio_settings(self.audio_prefs.settings());
        self.works_panel
            .session_mut()
            .apply_audio_settings(self.audio_prefs.settings());
    }

    /// Recomputes cache sizes on a worker; walking the model/vendor trees can
    /// take a moment on a cold disk.
    pub(crate) fn request_cache_stats(&mut self) {
        let Some(ticket) = self.requests.cache_stats() else {
            return;
        };
        crate::requests::spawn(self.events.clone(), ticket, || {
            crate::requests::RequestPayload::CacheStats(kba_bridge::cache_stats())
        });
    }

    /// First click only arms the inline confirmation in the cache row.
    fn ask_cache_clear(&mut self, kind: CacheKind, cx: &mut Context<Self>) {
        if self.cache_clearing.is_some() {
            return;
        }
        self.cache_confirm = Some(kind);
        cx.notify();
    }

    fn cancel_cache_clear(&mut self, cx: &mut Context<Self>) {
        self.cache_confirm = None;
        cx.notify();
    }

    /// Starts the destructive worker after the row's second click. Playback and
    /// recording are refused before spawning: the cache files are open then and
    /// Windows will not delete them.
    fn start_cache_clear(&mut self, kind: CacheKind, cx: &mut Context<Self>) {
        if self.cache_clearing.is_some() {
            return;
        }
        let state = self.main.snapshot();
        if state.take.recording || state.take.saving {
            self.status_line.error("录音中不能清理缓存".to_string());
            cx.notify();
            return;
        }
        if kind == CacheKind::Songs
            && (self.main.is_playing() || self.works_panel.session().is_playing())
        {
            self.status_line
                .error("请先停止播放再清理歌曲缓存".to_string());
            cx.notify();
            return;
        }

        self.cache_confirm = None;
        self.cache_clearing = Some(kind);
        self.status_line.info("正在清理缓存…".to_string());

        let events = self.events.clone();
        std::thread::spawn(move || {
            let result = match kind {
                CacheKind::Lyrics => kba_bridge::clear_lyrics_cache(),
                CacheKind::Songs => kba_bridge::clear_song_cache(),
                CacheKind::Videos => {
                    kba_bridge::clear_video_cache();
                    Ok(0)
                }
                CacheKind::Models => kba_bridge::clear_model_cache().map(|_| 0),
            };
            let _ = events.send(BackendEvent::CacheCleared { kind, result });
        });
        cx.notify();
    }

    /// Applies the worker result, then refreshes both the size readout and the
    /// library rows (clearing song caches marks every song unanalyzed).
    pub(crate) fn apply_cache_cleared(
        &mut self,
        kind: CacheKind,
        result: Result<usize, String>,
    ) -> bool {
        self.cache_clearing = None;
        self.cache_confirm = None;
        match result {
            Ok(count) => {
                let message = match kind {
                    CacheKind::Lyrics => {
                        format!("已清理 {count} 份歌词缓存；重新扫描会重新导入未分析歌曲的边车歌词")
                    }
                    CacheKind::Songs => {
                        format!("已清理 {count} 首歌曲的缓存，歌曲需要重新分析")
                    }
                    CacheKind::Videos => "已清理视频缓存".to_string(),
                    CacheKind::Models => "已清理模型缓存，下次分析会重新下载".to_string(),
                };
                self.status_line.info(message);
                if matches!(kind, CacheKind::Lyrics | CacheKind::Songs) {
                    self.requests.clear(Resource::SingLyrics);
                    self.requests.clear(Resource::LibraryLyrics);
                    self.requests.clear(Resource::WorksLyrics);
                }
                if kind == CacheKind::Songs {
                    self.wake_library_poller();
                }
            }
            Err(error) => {
                self.status_line.error(format!("清理缓存失败：{error}"));
            }
        }
        // The size readout must reflect the files that just disappeared; drop
        // any in-flight pre-clear measurement instead of waiting for it.
        self.requests.clear(Resource::CacheStats);
        self.request_cache_stats();
        true
    }

    fn persist_audio_settings(&self) {
        let settings = self.audio_prefs.settings().clone();
        std::thread::spawn(move || kba_bridge::save_audio_settings(&settings));
    }

    pub(crate) fn open_audio_settings(&mut self, cx: &mut Context<Self>) {
        self.overlays.close(OverlayId::SingMenu);
        self.open_overlay(OverlayId::AudioSettings);
        if !self.requests.audio_settings_loaded() {
            self.request_audio_settings();
        }
        self.request_input_devices();
        cx.notify();
    }

    fn close_audio_settings(&mut self, cx: &mut Context<Self>) {
        self.close_overlay(OverlayId::AudioSettings);
        cx.notify();
    }

    fn select_mic_device(&mut self, device: Option<String>, cx: &mut Context<Self>) {
        if self.main.snapshot().take.recording || self.main.snapshot().take.saving {
            self.status_line.error("录音中不能切换麦克风".to_string());
            cx.notify();
            return;
        }
        if self.main.snapshot().microphone.test_running {
            self.status_line
                .error("延迟测试中不能切换麦克风".to_string());
            cx.notify();
            return;
        }
        self.audio_prefs.set_mic_device(device);
        self.requests.mark_audio_settings_loaded();
        self.apply_audio_settings();
        self.persist_audio_settings();
        cx.notify();
    }

    fn set_latency_ms(&mut self, milliseconds: u32, cx: &mut Context<Self>) {
        self.audio_prefs.set_latency_ms(milliseconds);
        self.requests.mark_audio_settings_loaded();
        self.apply_audio_settings();
        self.persist_audio_settings();
        cx.notify();
    }

    fn adjust_latency_ms(&mut self, delta: i32, cx: &mut Context<Self>) {
        let next = (self.audio_prefs.settings().latency_ms as i32 + delta).clamp(0, 500) as u32;
        self.set_latency_ms(next, cx);
    }

    fn use_latency_test_result(&mut self, cx: &mut Context<Self>) {
        if let Some(milliseconds) = self.main.snapshot().microphone.test_result_ms {
            self.set_latency_ms(milliseconds, cx);
        }
    }

    fn start_latency_test(&mut self, cx: &mut Context<Self>) {
        if self.main.snapshot().take.recording || self.main.snapshot().take.saving {
            self.status_line.error("录音中不能测试延迟".to_string());
            cx.notify();
            return;
        }
        let Some(player) = self.main.player() else {
            self.status_line.error("音频还没有就绪".to_string());
            cx.notify();
            return;
        };
        player.start_latency_test();
        self.status_line.info("正在测试麦克风延迟…".to_string());
        cx.notify();
    }

    pub(crate) fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let analyzer = match self.analyzer {
            AnalyzerState::Ready => "已就绪",
            AnalyzerState::Missing => "未安装",
        };
        let state = self.main.snapshot();
        let analysis_busy = self.catalog.songs().iter().any(|song| {
            matches!(
                song.status,
                kba_core::SongStatus::Queued | kba_core::SongStatus::Analyzing
            )
        });
        let cache_busy = analysis_busy || state.take.recording || state.take.saving;
        let cache_stats = self.cache_stats;
        let cache_loading = self.requests.is_loading(Resource::CacheStats);
        let clearing = self.cache_clearing;

        let mut theme_row = div().flex().gap(px(12.0));
        for mode in ThemeMode::ALL {
            let preview = Theme::for_mode(mode);
            let selected = self.theme_mode == mode;
            let border = if selected {
                preview.accent
            } else {
                preview.border
            };
            theme_row = theme_row.child(
                div()
                    .id(SharedString::from(format!("theme-{}", mode.as_setting())))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .p(px(12.0))
                    .rounded(px(12.0))
                    .bg(rgb(if selected {
                        theme.surface_raised
                    } else {
                        theme.surface
                    }))
                    .border_1()
                    .border_color(rgb(border))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.set_theme_mode(mode, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(rgb(preview.background))
                            .border_1()
                            .border_color(rgb(preview.border))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .size(px(12.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(preview.accent)),
                                    )
                                    .child(
                                        div()
                                            .h(px(6.0))
                                            .w(px(64.0))
                                            .rounded(px(3.0))
                                            .bg(rgb(preview.text)),
                                    ),
                            )
                            .child(
                                div()
                                    .h(px(7.0))
                                    .w_full()
                                    .rounded(px(3.0))
                                    .bg(rgb(preview.surface_raised)),
                            )
                            .child(
                                div()
                                    .h(px(7.0))
                                    .w(px(96.0))
                                    .rounded(px(3.0))
                                    .bg(rgb(preview.muted)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(theme.text))
                                            .child(mode.label()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme.muted))
                                            .child(mode.description()),
                                    ),
                            )
                            .when(selected, |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(rgb(theme.accent))
                                        .child("✓ 使用中"),
                                )
                            }),
                    ),
            );
        }

        div()
            .flex()
            .flex_1()
            .justify_center()
            .overflow_hidden()
            .bg(rgb(theme.background))
            .text_color(rgb(theme.text))
            .child(
                div()
                    .id("settings-page")
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    .w(px(820.0))
                    .max_w(relative(1.0))
                    .h_full()
                    .overflow_y_scroll()
                    .px(px(28.0))
                    .py(px(28.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child("设置"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme.muted))
                                    .child("外观、音频与数据都保存在本机"),
                            ),
                    )
                    .child(settings_section(
                        theme,
                        "外观",
                        "选择应用的整体配色，切换后立即生效",
                        theme_row.into_any_element(),
                    ))
                    .child(settings_section(
                        theme,
                        "音频",
                        "麦克风设备、延迟补偿和延迟测试",
                        self.render_audio_settings_body(cx),
                    ))
                    .child(settings_section(
                        theme,
                        "数据",
                        "曲库、分析结果和录音都保存在本地",
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme.muted))
                                            .child("数据目录"),
                                    )
                                    .child(
                                        div()
                                            .p(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(theme.surface_raised))
                                            .text_xs()
                                            .text_color(rgb(theme.text))
                                            .child(self.data_dir.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .flex_wrap()
                                    .child(button(
                                        theme,
                                        ButtonSpec::label(
                                            "settings-open-recordings",
                                            ButtonKind::Action,
                                            "打开录音文件夹",
                                        ),
                                        cx,
                                        |view, _| view.open_recordings_dir(),
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme.muted))
                                            .child(format!("分析器：{analyzer}")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .pt(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::BOLD)
                                                            .child("缓存"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(theme.muted))
                                                            .child("清理后可重新生成，不会删除歌曲和录音"),
                                                    ),
                                            )
                                            .when(cache_loading, |this| {
                                                this.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(theme.muted))
                                                        .child("正在计算…"),
                                                )
                                            }),
                                    )
                                    .child(cache_row(
                                        theme,
                                        CacheKind::Lyrics,
                                        "歌词缓存",
                                        "缓存的歌词文本；重新扫描会重新导入未分析歌曲的 .lrc / .elrc",
                                        cache_stats.map(|stats| stats.lyrics_bytes),
                                        cache_clear_enabled(
                                            cache_stats.is_some_and(|stats| stats.lyrics_files > 0),
                                            clearing.is_some(),
                                        ),
                                        self.cache_confirm == Some(CacheKind::Lyrics),
                                        clearing == Some(CacheKind::Lyrics),
                                        cx,
                                    ))
                                    .child(cache_row(
                                        theme,
                                        CacheKind::Songs,
                                        "歌曲缓存",
                                        "歌词、伴奏/人声和分析结果；封面和原始歌曲保留",
                                        cache_stats.map(|stats| stats.songs_bytes),
                                        cache_clear_enabled(
                                            cache_stats.is_some_and(|stats| stats.songs_bytes > 0),
                                            cache_busy || clearing.is_some(),
                                        ),
                                        self.cache_confirm == Some(CacheKind::Songs),
                                        clearing == Some(CacheKind::Songs),
                                        cx,
                                    ))
                                    .child(cache_row(
                                        theme,
                                        CacheKind::Videos,
                                        "视频缓存",
                                        "多余的视频版本；当前使用的一个会保留",
                                        cache_stats
                                            .map(|stats| stats.clearable_videos_bytes),
                                        cache_clear_enabled(
                                            cache_stats.is_some_and(|stats| {
                                                stats.clearable_videos_bytes > 0
                                            }),
                                            clearing.is_some(),
                                        ),
                                        self.cache_confirm == Some(CacheKind::Videos),
                                        clearing == Some(CacheKind::Videos),
                                        cx,
                                    ))
                                    .child(cache_row(
                                        theme,
                                        CacheKind::Models,
                                        "模型缓存",
                                        "人声分离和识别模型；下次分析会重新下载",
                                        cache_stats.map(|stats| stats.models_bytes),
                                        cache_clear_enabled(
                                            cache_stats.is_some_and(|stats| stats.models_bytes > 0),
                                            cache_busy || clearing.is_some(),
                                        ),
                                        self.cache_confirm == Some(CacheKind::Models),
                                        clearing == Some(CacheKind::Models),
                                        cx,
                                    ))
                                    .when(analysis_busy, |this| {
                                        this.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme.muted))
                                                .child("分析进行中，歌曲和模型缓存暂不可清理"),
                                        )
                                    }),
                            )
                            .into_any_element(),
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn render_audio_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;

        kit::modal_scrim(
            div()
                .flex()
                .flex_col()
                .w(px(560.0))
                .max_h(px(720.0))
                .p(px(24.0))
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
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_weight(FontWeight::BOLD)
                                        .child("音频设置"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme.muted))
                                        .child("麦克风、延迟补偿和延迟测试"),
                                ),
                        )
                        .child(button(
                            theme,
                            ButtonSpec::label("audio-settings-close", ButtonKind::Action, "关闭"),
                            cx,
                            |view, cx| view.close_audio_settings(cx),
                        )),
                )
                .child(
                    div()
                        .id("audio-settings-scroll")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .pt(px(16.0))
                        .child(self.render_audio_settings_body(cx)),
                )
                .into_any_element(),
        )
    }

    fn render_audio_settings_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let state = self.main.snapshot();
        let latency = self.audio_prefs.settings().latency_ms;
        let selected_mic = self.audio_prefs.settings().preferred_mic.as_deref();

        let device_row =
            |id: SharedString, label: String, device: Option<String>, selected: bool| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(rgb(if selected {
                        theme.surface_raised
                    } else {
                        theme.surface
                    }))
                    .text_sm()
                    .text_color(rgb(if selected { theme.text } else { theme.muted }))
                    .cursor_pointer()
                    .hover(|this| this.bg(rgb(theme.surface_raised)))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.select_mic_device(device.clone(), cx);
                    }))
                    .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
                    .when(selected, |this| {
                        this.child(div().text_xs().text_color(rgb(theme.accent)).child("当前"))
                    })
                    .into_any_element()
            };

        let mut device_rows = Vec::new();
        device_rows.push(device_row(
            "mic-default".into(),
            "系统默认".to_string(),
            None,
            selected_mic.is_none(),
        ));
        for (index, name) in self.input_devices.iter().enumerate() {
            device_rows.push(device_row(
                format!("mic-device-{index}").into(),
                name.clone(),
                Some(name.clone()),
                selected_mic == Some(name.as_str()),
            ));
        }
        if let Some(preferred) = selected_mic
            && !self.input_devices.iter().any(|name| name == preferred)
        {
            device_rows.push(device_row(
                "mic-device-missing".into(),
                format!("{preferred}（不可用）"),
                Some(preferred.to_string()),
                true,
            ));
        }

        let current_mic = if state.microphone.available {
            state
                .microphone
                .device
                .as_deref()
                .unwrap_or("系统默认麦克风")
        } else if state.transport.status == PlayerStatus::Loading {
            "音频加载中…"
        } else {
            "未检测到可用麦克风"
        };
        let test_running = state.microphone.test_running;
        let test_result = state.microphone.test_result_ms;

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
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
                                    .child(format!("麦克风（当前：{current_mic}）")),
                            )
                            .child(button(
                                theme,
                                ButtonSpec::label("mic-refresh", ButtonKind::Action, "刷新")
                                    .enabled(!self.requests.is_loading(Resource::InputDevices)),
                                cx,
                                |view, cx| {
                                    view.request_input_devices();
                                    cx.notify();
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("mic-device-list")
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .max_h(px(230.0))
                            .overflow_y_scroll()
                            .children(device_rows),
                    )
                    .when(self.requests.is_loading(Resource::InputDevices), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.muted))
                                .child("正在读取麦克风列表…"),
                        )
                    })
                    .when_some(state.microphone.error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme.danger))
                                .child(error.to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(rgb(theme.surface_raised))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_sm()
                            .child(div().font_weight(FontWeight::BOLD).child("延迟补偿"))
                            .child(format!("{latency} ms")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .flex_wrap()
                            .child(button(
                                theme,
                                ButtonSpec::label("latency-down", ButtonKind::Action, "−10 ms")
                                    .enabled(latency > 0),
                                cx,
                                |view, cx| view.adjust_latency_ms(-10, cx),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label("latency-up", ButtonKind::Action, "+10 ms")
                                    .enabled(latency < 500),
                                cx,
                                |view, cx| view.adjust_latency_ms(10, cx),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label(
                                    "latency-test",
                                    ButtonKind::Action,
                                    if test_running {
                                        "测试中…"
                                    } else {
                                        "测试延迟"
                                    },
                                )
                                .primary()
                                .enabled(
                                    !test_running
                                        && state.microphone.available
                                        && !state.take.recording
                                        && !state.take.saving,
                                ),
                                cx,
                                |view, cx| view.start_latency_test(cx),
                            ))
                            .child(button(
                                theme,
                                ButtonSpec::label(
                                    "latency-default",
                                    ButtonKind::Action,
                                    "恢复 80 ms",
                                )
                                .enabled(latency != 80),
                                cx,
                                |view, cx| view.set_latency_ms(80, cx),
                            ))
                            .when_some(test_result, |this, milliseconds| {
                                this.child(button(
                                    theme,
                                    ButtonSpec::label(
                                        "latency-use-result",
                                        ButtonKind::Action,
                                        format!("采用 {milliseconds} ms"),
                                    ),
                                    cx,
                                    |view, cx| view.use_latency_test_result(cx),
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child(if test_running {
                                "正在播放测试音，约 1–2 秒后显示结果…".to_string()
                            } else if let Some(error) = state.microphone.test_error.as_ref() {
                                error.to_string()
                            } else if let Some(milliseconds) = test_result {
                                format!("测得往返延迟 {milliseconds} ms，可以点“采用”写入补偿。")
                            } else {
                                "测试会播放一声短音，用麦克风收回并测量往返延迟；测试时请保持安静。"
                                    .to_string()
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.muted))
                            .child("补偿用于录音对齐和评分；实时监听仍会保留系统延迟。"),
                    ),
            )
            .into_any_element()
    }
}
fn cache_clear_enabled(has_data: bool, blocked: bool) -> bool {
    has_data && !blocked
}

/// One cache group: name, what it holds, its size and the two-step clear
/// action. `bytes` is `None` while the first stats read is still in flight.
fn cache_row(
    theme: Theme,
    kind: CacheKind,
    title: &'static str,
    detail: &'static str,
    bytes: Option<u64>,
    enabled: bool,
    confirming: bool,
    clearing: bool,
    cx: &Context<RootView>,
) -> AnyElement {
    let key = match kind {
        CacheKind::Lyrics => "lyrics",
        CacheKind::Songs => "songs",
        CacheKind::Videos => "videos",
        CacheKind::Models => "models",
    };

    let actions = if confirming {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("cache-clear-{key}-yes")),
                    ButtonKind::Action,
                    "确认清理",
                )
                .primary(),
                cx,
                move |view, cx| view.start_cache_clear(kind, cx),
            ))
            .child(button(
                theme,
                ButtonSpec::label(
                    SharedString::from(format!("cache-clear-{key}-no")),
                    ButtonKind::Action,
                    "取消",
                ),
                cx,
                |view, cx| view.cancel_cache_clear(cx),
            ))
            .into_any_element()
    } else {
        button(
            theme,
            ButtonSpec::label(
                SharedString::from(format!("cache-clear-{key}")),
                ButtonKind::Action,
                if clearing { "清理中…" } else { "清理" },
            )
            .enabled(enabled && !clearing),
            cx,
            move |view, cx| view.ask_cache_clear(kind, cx),
        )
    };

    let size = bytes.map_or_else(|| "—".to_string(), format_bytes);

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .bg(rgb(theme.surface_raised))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .min_w(px(0.0))
                .child(div().text_sm().text_color(rgb(theme.text)).child(title))
                .child(div().text_xs().text_color(rgb(theme.muted)).child(detail)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .flex_shrink_0()
                .child(div().text_xs().text_color(rgb(theme.muted)).child(size))
                .child(actions),
        )
        .into_any_element()
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

fn settings_section(
    theme: Theme,
    title: &'static str,
    subtitle: &'static str,
    body: AnyElement,
) -> AnyElement {
    ui::settings_section(theme, title, subtitle, body)
}

#[cfg(test)]
mod tests {
    use super::format_bytes;

    #[test]
    fn cache_sizes_use_readable_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1 KB");
        assert_eq!(format_bytes(1536), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(6 * 1024 * 1024 * 1024), "6.0 GB");
    }
}
