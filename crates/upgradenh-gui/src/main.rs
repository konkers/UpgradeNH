#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod theme;

use app::UpgradeWizardApp;
use gpui::{
    App, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};
use gpui_platform::application;

fn main() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("UpgradeNH — GTNH Instance Migrator".into()),
                    ..Default::default()
                }),
                app_id: Some("upgradenh".into()),
                ..Default::default()
            };

            cx.open_window(options, |_window, cx| cx.new(UpgradeWizardApp::new))
                .detach_and_log_err(cx);
            cx.activate(true);
        });
}
