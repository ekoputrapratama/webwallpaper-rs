//! The tray icon and its menu, used on both platforms.

use anyhow::Result;
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::app::App;
use crate::themes;

pub enum Action {
    /// Show a theme; `None` means the built-in demo.
    ShowTheme(Option<String>),
    Reload,
    OpenFolder,
    Quit,
}

pub struct Tray {
    _icon: TrayIcon,
    themes: Vec<(CheckMenuItem, Option<String>)>,
    reload: MenuId,
    open_folder: MenuId,
    quit: MenuId,
}

impl Tray {
    pub fn new(app: &App) -> Result<Self> {
        let menu = Menu::new();
        let theme_menu = Submenu::new("Themes", true);
        let current = app.current_theme_id().map(str::to_string);

        let mut items = Vec::new();
        let demo = CheckMenuItem::new(
            "Demo",
            true,
            current.is_none() && app.config.url.is_empty(),
            None,
        );
        theme_menu.append(&demo)?;
        items.push((demo, None));
        let installed = themes::scan_themes();
        if !installed.is_empty() {
            theme_menu.append(&PredefinedMenuItem::separator())?;
        }
        for t in installed {
            let checked = current.as_deref() == Some(t.id.as_str());
            let item = CheckMenuItem::new(&t.name, true, checked, None);
            theme_menu.append(&item)?;
            items.push((item, Some(t.id)));
        }

        let reload = MenuItem::new("Reload", true, None);
        let open_folder = MenuItem::new("Open themes folder", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[
            &theme_menu,
            &reload,
            &open_folder,
            &PredefinedMenuItem::separator(),
            &quit,
        ])?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("WebWallpaper")
            .with_icon(make_icon())
            .build()?;

        Ok(Self {
            _icon: icon,
            themes: items,
            reload: reload.id().clone(),
            open_folder: open_folder.id().clone(),
            quit: quit.id().clone(),
        })
    }

    /// Menu clicks since the last call.
    pub fn poll(&self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            let id = event.id;
            if id == self.reload {
                out.push(Action::Reload);
            } else if id == self.open_folder {
                out.push(Action::OpenFolder);
            } else if id == self.quit {
                out.push(Action::Quit);
            } else if let Some((_, theme)) = self.themes.iter().find(|(item, _)| item.id() == &id) {
                out.push(Action::ShowTheme(theme.clone()));
            }
        }
        out
    }

    /// Ticks the theme that is now showing.
    pub fn mark_current(&self, current: Option<&str>) {
        for (item, id) in &self.themes {
            item.set_checked(id.as_deref() == current);
        }
    }
}

/// A small glowing-circle icon, drawn in code so no image files are needed.
fn make_icon() -> Icon {
    const N: u32 = 32;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    let c = (N as f32 - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let d = (dx * dx + dy * dy).sqrt() / c;
            let alpha = ((1.0 - d) * 4.0).clamp(0.0, 1.0);
            let t = y as f32 / N as f32;
            rgba.extend_from_slice(&[
                (60.0 + 120.0 * t) as u8,
                (140.0 + 60.0 * (1.0 - t)) as u8,
                235,
                (alpha * 255.0) as u8,
            ]);
        }
    }
    Icon::from_rgba(rgba, N, N).expect("valid icon")
}
