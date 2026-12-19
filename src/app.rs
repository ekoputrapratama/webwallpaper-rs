//! State shared by the Windows and Linux front ends.

use crate::config::Config;
use crate::content::{Content, Server};
use crate::themes;

pub struct App {
    pub config: Config,
    pub content: Content,
    pub server: Server,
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
        }
    }

    /// Switches to a theme (`None` = the built-in demo), saves the choice and
    /// returns the address every web view should load.
    pub fn switch_theme(&mut self, id: Option<&str>) -> String {
        let content = match id.and_then(themes::find_theme) {
            Some(t) => Content::Theme(t),
            None => Content::Demo,
        };
        self.config.url.clear();
        self.config.theme = match &content {
            Content::Theme(t) => t.id.clone(),
            _ => String::new(),
        };
        if let Err(err) = self.config.save() {
            log::warn!("couldn't save settings: {err:#}");
        }
        self.server.set_content(&content);
        log::info!("switching to {}", content.label());
        self.content = content;
        self.content.start_url()
    }

    /// Shows a web page instead of a theme, and saves it.
    pub fn show_url(&mut self, url: &str) {
        self.config.url = url.to_string();
        if let Err(err) = self.config.save() {
            log::warn!("couldn't save settings: {err:#}");
        }
        let content = Content::Url(url.to_string());
        self.server.set_content(&content);
        log::info!("showing {url}");
        self.content = content;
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
