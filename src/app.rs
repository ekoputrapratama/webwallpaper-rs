//! State shared by the Windows and Linux front ends.

use crate::config::{Config, ScreenConfig};
use crate::content::{Content, Server};
use crate::themes;

pub struct App {
    pub config: Config,
    /// The main choice, shown on every screen that has none of its own.
    pub content: Content,
    pub server: Server,
    /// One label per screen, left to right, as the platform found them.
    pub monitors: Vec<String>,
}

impl App {
    pub fn new(config: Config) -> Self {
        let content = Content::from_config(&config);
        let server = Server::new(&content);
        log::info!("showing {}", content.label());
        Self {
            config,
            content,
            server,
            monitors: Vec::new(),
        }
    }

    /// Called by the platform with the screens it found (left to right).
    pub fn set_monitors(&mut self, labels: Vec<String>) {
        self.monitors = labels;
        self.sync_server();
    }

    /// What screen `index` shows.
    pub fn screen_content(&self, index: usize) -> Content {
        Content::for_screen(&self.config, index)
    }

    /// The address screen `index`'s web view should load.
    pub fn screen_url(&self, index: usize) -> String {
        self.screen_content(index).start_url(index)
    }

    /// Whether screen `index` has its own choice.
    pub fn screen_is_custom(&self, index: usize) -> bool {
        self.config.screens.get(index).is_some_and(|s| s.is_set())
    }

    fn sync_server(&self) {
        let screens: Vec<Content> = (0..self.monitors.len().max(self.config.screens.len()))
            .map(|i| self.screen_content(i))
            .collect();
        self.server.set_contents(&self.content, &screens);
    }

    fn save(&self) {
        if let Err(err) = self.config.save() {
            log::warn!("couldn't save settings: {err:#}");
        }
    }

    fn screen_slot(&mut self, index: usize) -> &mut ScreenConfig {
        if self.config.screens.len() <= index {
            self.config
                .screens
                .resize(index + 1, ScreenConfig::default());
        }
        &mut self.config.screens[index]
    }

    /// Shows a theme (`None` = the built-in demo) on one screen, or on all of
    /// them when `screen` is `None` (which also clears per-screen choices).
    pub fn switch_theme(&mut self, screen: Option<usize>, id: Option<&str>) {
        let theme = id.and_then(themes::find_theme);
        match screen {
            None => {
                self.config.url.clear();
                self.config.theme = theme.as_ref().map(|t| t.id.clone()).unwrap_or_default();
                self.config.screens.clear();
                self.content = theme.map(Content::Theme).unwrap_or(Content::Demo);
                log::info!("switching every screen to {}", self.content.label());
            }
            Some(i) => {
                let label = theme.as_ref().map(|t| t.name.clone());
                *self.screen_slot(i) = ScreenConfig {
                    url: String::new(),
                    demo: theme.is_none(),
                    theme: theme.map(|t| t.id).unwrap_or_default(),
                };
                log::info!(
                    "switching screen {} to {}",
                    i + 1,
                    label.as_deref().unwrap_or("Demo")
                );
            }
        }
        self.save();
        self.sync_server();
    }

    /// Shows a web page on one screen, or on all of them.
    pub fn show_url(&mut self, screen: Option<usize>, url: &str) {
        match screen {
            None => {
                self.config.url = url.to_string();
                self.config.screens.clear();
                self.content = Content::Url(url.to_string());
            }
            Some(i) => {
                *self.screen_slot(i) = ScreenConfig {
                    url: url.to_string(),
                    ..Default::default()
                };
            }
        }
        log::info!("showing {url}");
        self.save();
        self.sync_server();
    }

    /// Lets screen `index` follow the main choice again.
    pub fn reset_screen(&mut self, index: usize) {
        if let Some(slot) = self.config.screens.get_mut(index) {
            *slot = ScreenConfig::default();
            while self.config.screens.last().is_some_and(|s| !s.is_set()) {
                self.config.screens.pop();
            }
            self.save();
            self.sync_server();
        }
    }

    /// Stops using a theme that's going away: screens that chose it follow the
    /// main choice, and if it was the main choice that becomes the demo.
    /// Returns true when anything changed.
    pub fn forget_theme(&mut self, id: &str) -> bool {
        let mut changed = false;
        for slot in &mut self.config.screens {
            if !slot.demo && slot.url.trim().is_empty() && slot.theme == id {
                *slot = ScreenConfig::default();
                changed = true;
            }
        }
        if self.current_theme_id() == Some(id) {
            self.config.theme.clear();
            self.content = Content::Demo;
            changed = true;
        }
        if changed {
            self.save();
            self.sync_server();
        }
        changed
    }

    pub fn current_theme_id(&self) -> Option<&str> {
        match &self.content {
            Content::Theme(t) => Some(&t.id),
            _ => None,
        }
    }

    pub fn open_themes_folder(&self) {
        let dir = themes::user_theme_dir();
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(windows)]
        let opener = "explorer";
        #[cfg(not(windows))]
        let opener = "xdg-open";
        if let Err(err) = std::process::Command::new(opener).arg(&dir).spawn() {
            log::warn!("couldn't open {}: {err}", dir.display());
        }
    }
}
