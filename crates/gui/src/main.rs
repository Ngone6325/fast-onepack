#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod i18n;
mod model;
mod runner;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::app::OnepackApp;

fn main() {
    gpui_kit::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1180.), px(780.)),
                    cx,
                ))),
                window_min_size: Some(size(px(920.), px(620.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(i18n::Lang::default().t().window_title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| OnepackApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}
