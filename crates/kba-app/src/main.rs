#![cfg_attr(
    all(windows, not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod play_queue;
mod playback_session;
mod requests;
mod root;
mod task_slot;
mod text_input;

use gpui::{App, AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};

fn main() {
    if let Err(error) = kba_bridge::init() {
        eprintln!("kba: {error}");
    }

    if std::env::args().any(|arg| arg == "--doctor") {
        let report = format!(
            "data: {}\nanalyzer: {:?}",
            kba_bridge::data_dir().display(),
            kba_bridge::analyzer_state()
        );
        #[cfg(all(windows, not(debug_assertions)))]
        {
            rfd::MessageDialog::new()
                .set_title("K吧 诊断")
                .set_description(report)
                .show();
        }
        #[cfg(not(all(windows, not(debug_assertions))))]
        {
            println!("{report}");
        }
        return;
    }

    // Cheap file probe; done before the GPUI main loop so the UI never touches
    // app-core synchronously.
    let ready = kba_bridge::is_ready();

    Application::new().run(move |cx: &mut App| {
        let mut bindings = text_input::bindings().to_vec();
        bindings.push(gpui::KeyBinding::new("escape", root::CloseTopOverlay, None));
        cx.bind_keys(bindings);
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("K吧".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(960.0), px(600.0))),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| root::RootView::new(ready, cx));
                let weak_view = view.downgrade();
                window.on_window_should_close(cx, move |_window, cx| {
                    weak_view
                        .update(cx, |view, cx| view.request_exit(cx))
                        .unwrap_or(true)
                });
                view
            },
        )
        .expect("failed to open the K吧 window");
    });
}
