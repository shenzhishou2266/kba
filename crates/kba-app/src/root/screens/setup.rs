//! First-run setup wizard: analyzer install state and its render entry.

use super::super::*;

use crate::task_slot;
use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, div, px, rgb};
use kba_ui::button::{ButtonKind, ButtonSpec};

/// First-run analyzer installer. `ready` and `analyzer` stay on the shell:
/// this panel only owns the wizard's install/progress/error state.
#[derive(Default)]
pub(crate) struct SetupPanel {
    installing: bool,
    setup: Option<kba_bridge::SetupProgress>,
    setup_error: Option<String>,
}

impl SetupPanel {
    pub(crate) fn install(&mut self, events: Sender<BackendEvent>) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.setup_error = None;
        self.setup = Some(kba_bridge::SetupProgress {
            step: "准备".to_string(),
            percent: 0,
            action: "正在检查安装目标…".to_string(),
        });

        let progress_events = events.clone();
        task_slot::spawn(events, move || {
            let result = kba_bridge::run_vendor_setup(move |progress| {
                let _ = progress_events.send(BackendEvent::SetupProgress(progress));
            });
            BackendEvent::SetupDone(result)
        });
    }

    pub(crate) fn apply_progress(&mut self, progress: kba_bridge::SetupProgress) {
        self.setup = Some(progress);
    }

    /// Returns `true` when the install finished and the shell should go ready.
    pub(crate) fn apply_done(&mut self, result: Result<(), String>) -> bool {
        self.installing = false;
        match result {
            Ok(()) => {
                self.setup = None;
                self.setup_error = None;
                true
            }
            Err(error) => {
                self.setup_error = Some(error);
                false
            }
        }
    }

    pub(crate) fn render_wizard(
        &self,
        theme: Theme,
        data_dir: &str,
        cx: &mut Context<RootView>,
    ) -> AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(22.0))
            .w(px(560.0))
            .p(px(32.0))
            .rounded(px(14.0))
            .bg(rgb(theme.surface))
            .border_1()
            .border_color(rgb(theme.border))
            .child(brand_wordmark(theme, 34.0))
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .child("首次运行：安装分析器"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(theme.muted))
                    .child("K吧 需要 ffmpeg、Python 和分析模型来分离伴奏与人声。首次运行会下载数 GB 文件，请保持网络连接。"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme.muted))
                    .child(format!("数据目录：{data_dir}")),
            );

        if let Some(progress) = self.setup.as_ref() {
            body = body
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .text_sm()
                        .child(progress.step.clone())
                        .child(format!("{}%", progress.percent)),
                )
                .child(progress_bar(theme, progress.percent as f32 / 100.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme.muted))
                        .truncate()
                        .child(progress.action.clone()),
                );
        }

        if let Some(error) = self.setup_error.as_ref() {
            body = body.child(
                div()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(rgb(theme.surface_raised))
                    .text_xs()
                    .text_color(rgb(theme.danger))
                    .child(error.clone()),
            );
        }

        let label = if self.installing {
            "安装中…"
        } else if self.setup_error.is_some() {
            "重试安装"
        } else {
            "开始安装"
        };

        body = body.child(button(
            theme,
            ButtonSpec::label("install", ButtonKind::Action, label)
                .primary()
                .enabled(!self.installing),
            cx,
            |view, _| {
                let events = view.events.clone();
                view.setup_panel.install(events);
            },
        ));

        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .size_full()
            .bg(rgb(theme.background))
            .text_color(rgb(theme.text))
            .font_family("Microsoft YaHei UI")
            .child(body)
            .into_any_element()
    }
}
