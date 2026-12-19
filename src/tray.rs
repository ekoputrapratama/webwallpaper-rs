//! The tray icon and its menu, used on both platforms.

use anyhow::Result;
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app::App;
use crate::themes;

pub enum Action {
    /// Open the WebWallpaper window (theme store and settings).
    OpenWindow,
    /// Show a theme; `None` means the built-in demo.
    ShowTheme(Option<String>),
    Reload,
    OpenFolder,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
    theme_menu: Submenu,
    themes: Vec<(CheckMenuItem, Option<String>)>,
    separator: Option<PredefinedMenuItem>,
    open: MenuId,
    reload: MenuId,
    open_folder: MenuId,
    quit: MenuId,
}

impl Tray {
    pub fn new(app: &App) -> Result<Self> {
        let menu = Menu::new();
        let theme_menu = Submenu::new("Themes", true);
        let open = MenuItem::new("Open WebWallpaper…", true, None);
        let reload = MenuItem::new("Reload", true, None);
        let open_folder = MenuItem::new("Open themes folder", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &theme_menu,
            &reload,
            &open_folder,
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            // Left click opens the window; right click shows the menu.
            .with_menu_on_left_click(false)
            .with_tooltip("WebWallpaper")
            .with_icon(make_icon())
            .build()?;

        let mut tray = Self {
            _icon: icon,
            theme_menu,
            themes: Vec::new(),
            separator: None,
            open: open.id().clone(),
            reload: reload.id().clone(),
            open_folder: open_folder.id().clone(),
            quit: quit.id().clone(),
        };
        tray.refresh(app)?;
        Ok(tray)
    }

    /// Rebuilds the Themes submenu from what's installed now.
    pub fn refresh(&mut self, app: &App) -> Result<()> {
        for (item, _) in self.themes.drain(..) {
            self.theme_menu.remove(&item)?;
        }
        if let Some(sep) = self.separator.take() {
            self.theme_menu.remove(&sep)?;
        }
        let current = app.current_theme_id().map(str::to_string);
        let demo = CheckMenuItem::new(
            "Demo",
            true,
            current.is_none() && app.config.url.is_empty(),
            None,
        );
        self.theme_menu.append(&demo)?;
        self.themes.push((demo, None));
        let installed = themes::scan_themes();
        if !installed.is_empty() {
            let sep = PredefinedMenuItem::separator();
            self.theme_menu.append(&sep)?;
            self.separator = Some(sep);
        }
        for t in installed {
            let checked = current.as_deref() == Some(t.id.as_str());
            let item = CheckMenuItem::new(&t.name, true, checked, None);
            self.theme_menu.append(&item)?;
            self.themes.push((item, Some(t.id)));
        }
        Ok(())
    }

    /// Menu clicks since the last call.
    pub fn poll(&self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id;
            if id == self.open {
                out.push(Action::OpenWindow);
            } else if id == self.reload {
                out.push(Action::Reload);
            } else if id == self.open_folder {
                out.push(Action::OpenFolder);
            } else if id == self.quit {
                out.push(Action::Quit);
            } else if let Some((_, theme)) = self.themes.iter().find(|(item, _)| item.id() == &id) {
                out.push(Action::ShowTheme(theme.clone()));
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                out.push(Action::OpenWindow);
            }
        }
        out
    }

    /// Ticks the theme that is now showing.
    pub fn mark_current(&self, app: &App) {
        let current = app.current_theme_id();
        let showing_url = !app.config.url.is_empty();
        for (item, id) in &self.themes {
            item.set_checked(!showing_url && id.as_deref() == current);
        }
    }
}

/// The app icon: from the program's resources on Windows (so it matches the
/// .exe), otherwise from the 32×32 copy in assets/.
fn make_icon() -> Icon {
    #[cfg(windows)]
    if let Ok(icon) = Icon::from_resource(1, Some((32, 32))) {
        return icon;
    }
    Icon::from_rgba(ICON_32.to_vec(), 32, 32).expect("valid icon")
}

const ICON_32: &[u8] = include_bytes!("../assets/icon-32.rgba");
