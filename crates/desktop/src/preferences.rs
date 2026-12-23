//! Choices about the application itself, not about any connection.

use std::{env, fs, io, path::PathBuf};

use directories::BaseDirs;
use gpui_kit::{
    App, Window,
    component::{Theme, ThemeMode},
    px,
};
use serde::{Deserialize, Serialize};

const MENU_ENTRY: &str = include_str!("../../../packaging/univpn.desktop");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn apply(self, window: Option<&mut Window>, cx: &mut App) {
        match self {
            Self::System => Theme::sync_system_appearance(window, cx),
            Self::Light => Theme::change(ThemeMode::Light, window, cx),
            Self::Dark => Theme::change(ThemeMode::Dark, window, cx),
        }
        Theme::global_mut(cx).window_radius = px(12.);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub appearance: Appearance,
    /// Where the tray icon was last clicked, for a panel opened without it.
    pub tray_icon: Option<[i32; 2]>,
}

impl Preferences {
    /// The saved preferences. A missing or damaged file means the defaults:
    /// nothing in it is worth an error.
    pub fn load() -> Self {
        config_file("univpn/desktop.toml")
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        write("univpn/desktop.toml", &text)
    }
}

const AUTOSTART: &str = "autostart/univpn.desktop";

pub fn starts_at_login() -> bool {
    config_file(AUTOSTART).is_some_and(|path| path.exists())
}

pub fn set_starts_at_login(start: bool) -> io::Result<()> {
    if start {
        return write(
            AUTOSTART,
            &autostart_entry(&env::current_exe()?.to_string_lossy()),
        );
    }
    match config_file(AUTOSTART).map(fs::remove_file) {
        Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Points an entry saved by an earlier version, perhaps from another
/// folder, at this program.
pub fn refresh_start_at_login() -> io::Result<()> {
    match starts_at_login() {
        true => set_starts_at_login(true),
        false => Ok(()),
    }
}

/// The menu entry, starting this program without a window.
fn autostart_entry(program: &str) -> String {
    let quoted = program.replace('\\', "\\\\").replace('"', "\\\"");
    MENU_ENTRY
        .lines()
        .map(|line| match line.starts_with("Exec=") {
            true => format!("Exec=\"{quoted}\" --background\n"),
            false => format!("{line}\n"),
        })
        .collect()
}

fn config_file(path: &str) -> Option<PathBuf> {
    Some(BaseDirs::new()?.config_dir().join(path))
}

fn write(path: &str, text: &str) -> io::Result<()> {
    let path = config_file(path).ok_or(io::ErrorKind::NotFound)?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_autostart_entry_opens_no_window() {
        let entry = autostart_entry("/opt/my programs/univpn-desktop");
        assert!(entry.contains("\nExec=\"/opt/my programs/univpn-desktop\" --background\n"));
        assert_eq!(entry.matches("Exec=").count(), 1);
        assert!(entry.contains("\nIcon=univpn-rs\n"));
    }
}
