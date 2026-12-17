#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod theme;

#[cfg(target_os = "linux")]
use std::sync::Arc;

use app::UpgradeWizardApp;
use gpui::prelude::*;
use gpui::{App, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_platform::application;
#[cfg(target_os = "linux")]
use image::RgbaImage;

#[cfg(target_os = "linux")]
fn load_x11_window_icon() -> Option<Arc<RgbaImage>> {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon-64.png");
    let decoded = image::load_from_memory(ICON_PNG).ok()?.into_rgba8();
    Some(Arc::new(decoded))
}

fn main() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1000.0), px(700.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.0), px(660.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("UpgradeNH — GTNH Instance Migrator".into()),
                    ..Default::default()
                }),
                app_id: Some("upgradenh".into()),
                #[cfg(target_os = "linux")]
                icon: load_x11_window_icon(),
                ..Default::default()
            };

            cx.open_window(options, |_window, cx| cx.new(UpgradeWizardApp::new))
                .detach_and_log_err(cx);
            cx.activate(true);
        });
}
