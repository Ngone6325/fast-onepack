#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod i18n;
mod icons;
mod model;
mod runner;
mod storage;
mod theme;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::app::{NavView, OnepackApp};
use crate::storage::load_settings;

fn env_override_theme(default_dark: bool) -> bool {
    match std::env::var("FAST_ONEPACK_GUI_THEME")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("dark") => true,
        Some("light") => false,
        _ => default_dark,
    }
}

fn env_override_view() -> NavView {
    match std::env::var("FAST_ONEPACK_GUI_VIEW")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("config") => NavView::Config,
        Some("inspect") => NavView::Inspect,
        Some("doctor") => NavView::Doctor,
        Some("settings") => NavView::Settings,
        _ => NavView::Build,
    }
}

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key).ok().as_deref(),
        Some("1" | "true" | "yes")
    )
}

fn main() {
    let mut settings = load_settings();
    settings.is_dark = env_override_theme(settings.is_dark);
    if env_flag("FAST_ONEPACK_GUI_COLLAPSED") {
        settings.sidebar_collapsed = true;
    }
    let initial_view = env_override_view();
    let initial_advanced = env_flag("FAST_ONEPACK_GUI_ADVANCED");

    gpui_kit::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme::apply_theme(settings.is_dark, cx);

            let title = settings.lang.t().window_title;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1120.), px(740.)),
                    cx,
                ))),
                window_min_size: Some(size(px(840.), px(560.))),
                window_decorations: Some(WindowDecorations::Client),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(13.))),
                }),
                ..TitleBar::window_options()
            };

            let settings_clone = settings.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    OnepackApp::new(settings_clone, initial_view, initial_advanced, window, cx)
                })
            })
            .detach_and_log_err(cx);
        });
}
