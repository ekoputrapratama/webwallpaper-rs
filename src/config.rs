//! User settings, stored as JSON in the platform config folder
//! (`%APPDATA%\webwallpaper\config.json` on Windows,
//! `~/.config/webwallpaper/config.json` on Linux).

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// A web address to show. Wins over `theme` when both are set.
    pub url: String,
    /// The id (folder name) of an installed theme.
    pub theme: String,
    /// Let videos and audio start without a click.
    pub autoplay: bool,
    /// Windows only: how to find the layer behind the icons.
    /// `auto`, `classic` (Windows 10 / 11 before 24H2) or `raised` (Windows 11 24H2+).
    pub windows_mode: String,
    /// Silence the wallpaper's sound.
    pub mute: bool,
    /// Windows only: stop drawing while a full-screen app or game is in front.
    pub pause_fullscreen: bool,
    /// Windows only: pause while nobody uses the PC, so the screen can dim
    /// and turn off.
    pub pause_idle: bool,
    /// Windows only: pause while one of these programs is open, even in a small
    /// window. File names like `eden.exe`; an empty list turns this off.
    pub pause_apps: Vec<String>,
    /// Page zoom for the wallpaper, 1.0 = 100%.
    pub zoom: f64,
    /// Per-screen choices, numbered left to right. A screen with nothing set
    /// shows the main choice (`url` / `theme` above).
    pub screens: Vec<ScreenConfig>,
}

/// What one screen shows when it differs from the main choice.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ScreenConfig {
    pub url: String,
    pub theme: String,
    /// The built-in demo on this screen.
    pub demo: bool,
}

impl ScreenConfig {
    pub fn is_set(&self) -> bool {
        self.demo || !self.url.trim().is_empty() || !self.theme.is_empty()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            url: String::new(),
            theme: String::new(),
            autoplay: true,
            windows_mode: "auto".into(),
            mute: false,
            pause_fullscreen: true,
            pause_idle: true,
            pause_apps: crate::pause_apps::defaults(),
            zoom: 1.0,
            screens: Vec::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("webwallpaper")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

impl Config {
    pub fn load() -> Self {
        let path = config_path();
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
                log::warn!("ignoring unreadable config {}: {err}", path.display());
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        fs::create_dir_all(config_dir())?;
        fs::write(config_path(), serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"theme":"sakura"}"#).unwrap();
        assert_eq!(cfg.theme, "sakura");
        assert!(cfg.autoplay);
        assert_eq!(cfg.windows_mode, "auto");
        assert!(cfg.pause_fullscreen);
        assert!(cfg.pause_idle);
        assert_eq!(cfg.zoom, 1.0);
    }

    #[test]
    fn settings_saved_before_the_app_list_get_the_starting_list() {
        // As 0.1.2 saves them.
        let saved = r#"{"url":"","theme":"sakura","autoplay":true,"windows_mode":"auto",
            "mute":true,"pause_fullscreen":false,"pause_idle":true,"zoom":1.5,
            "screens":[{"url":"","theme":"rain","demo":false}]}"#;
        let cfg: Config = serde_json::from_str(saved).unwrap();
        assert_eq!(cfg.pause_apps, ["fritchii.exe", "eden.exe"]);
        assert!(cfg.mute && !cfg.pause_fullscreen);
        assert_eq!(cfg.screens[0].theme, "rain");
    }

    #[test]
    fn an_emptied_app_list_stays_empty() {
        let cfg = Config {
            pause_apps: Vec::new(),
            ..Config::default()
        };
        let text = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert!(back.pause_apps.is_empty());
    }
}
