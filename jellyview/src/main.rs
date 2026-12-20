//! Jellyview: a desktop Jellyfin viewer built with GPUI.
//!
//! Usage: `jellyview [--fullscreen] [--check-hwdec]`. Playback is handed to mpv (override with
//! `JELLYVIEW_PLAYER` / `JELLYVIEW_PLAYER_ARGS`), which plays the original file and decodes it
//! locally; the server never transcodes.

mod app;
mod assets;
mod backdrop;
mod cast;
mod cec;
mod config;
mod hwdec;
mod image_cache;
mod jellyfin;
mod net;
mod player;
mod text_field;
mod theme;
mod ui;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("jellyview=info"))
        .init();

    if std::env::args().any(|arg| arg == "--check-hwdec") {
        print!("{}", hwdec::caps().report());
        return;
    }

    // Probe decoders early so the first playback doesn't wait for it.
    std::thread::spawn(|| {
        let caps = hwdec::caps();
        log::info!(
            "hardware decoding: player={} hwdec={}",
            caps.player.display(),
            caps.mpv_hwdec()
        );
    });

    let fullscreen = std::env::args().any(|arg| arg == "--fullscreen" || arg == "-f")
        || std::env::var("JELLYVIEW_FULLSCREEN").is_ok_and(|v| v == "1");

    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            app::init(cx);

            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            let options = WindowOptions {
                window_bounds: Some(if fullscreen {
                    WindowBounds::Fullscreen(bounds)
                } else {
                    WindowBounds::Windowed(bounds)
                }),
                titlebar: Some(TitlebarOptions {
                    title: Some("Jellyview".into()),
                    ..Default::default()
                }),
                app_id: Some("jellyview".into()),
                window_min_size: Some(size(px(640.), px(400.))),
                ..Default::default()
            };
            cx.open_window(options, |window, cx| {
                cx.new(|cx| app::JellyView::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
