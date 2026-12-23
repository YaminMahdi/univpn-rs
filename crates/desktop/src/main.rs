//! The univpn-rs desktop application.

mod activity_view;
mod application;
mod assets;
mod connection_form;
mod connection_row;
mod connections;
mod details;
mod format;
mod launch;
mod notice;
mod panel;
mod panel_frame;
mod passwords;
mod preferences;
mod prompts;
mod service;
#[cfg(test)]
mod tests;
mod tray;
mod workspace;

use std::env;

use gpui_kit::QuitMode;

use crate::{application::Application, assets::AppAssets, launch::Launch};

/// The name shown in the header, window titles and the tray.
const APP_TITLE: &str = "UniVPN Rust Client";

fn main() -> anyhow::Result<()> {
    let in_background = env::args()
        .skip(1)
        .any(|argument| argument == "--background");
    let Launch::First(instance) = launch::claim() else {
        return Ok(());
    };
    // Not worth failing over: the entry is redone when it is next switched on.
    preferences::refresh_start_at_login().ok();
    let store = univpn_core::profile::ProfileStore::open_default()?;
    gpui_kit::application()
        .with_assets(AppAssets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            panel_frame::init(gpui_kit::init, cx);
            cx.set_app_identity("univpn", "univpn-rs");
            Application::start(store, instance, in_background, cx);
        });
    Ok(())
}
