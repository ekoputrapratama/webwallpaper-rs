//! Linux: one GTK window per monitor with a WebKitGTK view inside.
//!
//! - Wayland (KDE Plasma 6, Hyprland, Sway, COSMIC, wlroots): a layer-shell surface
//!   on the background layer, under every window and the desktop icons.
//! - X11: a window marked as the desktop (`_NET_WM_WINDOW_TYPE_DESKTOP`), which
//!   window managers keep below everything else.
//! - GNOME on Wayland doesn't offer layer-shell to apps, so it isn't supported yet.

mod layer_shell;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtUnix};

use self::layer_shell::LayerShell;
use crate::app::App;
use crate::content::PROTOCOL;
use crate::tray::{Action, Tray};

fn is_wayland(display: &gdk::Display) -> bool {
    display.type_().name() == "GdkWaylandDisplay"
}

pub fn show_error(_msg: &str) {
    // Errors already go to stderr; desktop notifications can come later.
}

pub fn diagnose() {
    if gtk::init().is_err() {
        println!("GTK couldn't start (no display?)");
        return;
    }
    let Some(display) = gdk::Display::default() else {
        println!("no display");
        return;
    };
    println!("display backend: {}", display.type_().name());
    let layer = LayerShell::load();
    println!(
        "gtk-layer-shell: {}",
        match &layer {
            Some(l) if l.is_supported() => "loaded, supported by this compositor",
            Some(_) => "loaded, NOT supported by this compositor",
            None => "not installed",
        }
    );
    for i in 0..display.n_monitors() {
        if let Some(m) = display.monitor(i) {
            let g = m.geometry();
            println!(
                "monitor {i}: {} {}x{} at {},{} scale {}",
                m.model().map(|s| s.to_string()).unwrap_or_default(),
                g.width(),
                g.height(),
                g.x(),
                g.y(),
                m.scale_factor()
            );
        }
    }
}

struct Screen {
    window: gtk::Window,
    webview: WebView,
}

pub fn run(app: App) -> Result<()> {
    gtk::init().context("GTK couldn't start")?;
    let display = gdk::Display::default().context("no display")?;

    let layer = if is_wayland(&display) {
        match LayerShell::load() {
            Some(l) if l.is_supported() => Some(l),
            Some(_) => bail!(
                "this Wayland desktop doesn't let apps draw on the background layer \
                 (GNOME doesn't). Try an X11 session, or on KDE Plasma use webwallpaper-kde."
            ),
            None => bail!(
                "Wayland needs the gtk-layer-shell library \
                 (Debian/Ubuntu: sudo apt install libgtk-layer-shell0, Arch: sudo pacman -S gtk-layer-shell)"
            ),
        }
    } else {
        None
    };

    let data_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("webwallpaper")
        .join("webkit");
    // Leaked on purpose: it has to outlive every web view, which live until exit.
    let context: &'static mut WebContext = Box::leak(Box::new(WebContext::new(Some(data_dir))));

    let start_url = app.content.start_url();
    let mut screens = Vec::new();
    for i in 0..display.n_monitors() {
        let Some(monitor) = display.monitor(i) else {
            continue;
        };
        let geom = monitor.geometry();
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("WebWallpaper");
        window.set_decorated(false);
        window.set_skip_taskbar_hint(true);
        window.set_skip_pager_hint(true);
        window.set_accept_focus(false);

        if let Some(layer) = &layer {
            layer.make_background(&window, &monitor)?;
        } else {
            window.set_type_hint(gdk::WindowTypeHint::Desktop);
            window.set_keep_below(true);
            window.stick();
            window.move_(geom.x(), geom.y());
            window.set_default_size(geom.width(), geom.height());
        }

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&container);

        let mut builder = WebViewBuilder::new_with_web_context(context)
            .with_url(&start_url)
            .with_autoplay(app.config.autoplay);
        if screens.is_empty() {
            // The scheme belongs to the shared context, so register it once.
            let server = app.server.clone();
            builder =
                builder.with_custom_protocol(PROTOCOL.into(), move |_id, req| server.handle(req));
        }
        let webview = builder
            .build_gtk(&container)
            .context("couldn't create the web view")?;
        window.show_all();
        log::info!(
            "monitor {i}: {}x{} at {},{}",
            geom.width(),
            geom.height(),
            geom.x(),
            geom.y()
        );
        screens.push(Screen { window, webview });
    }
    if screens.is_empty() {
        bail!("no monitors found");
    }

    let tray = match Tray::new(&app) {
        Ok(t) => Some(t),
        Err(err) => {
            log::warn!("no tray icon ({err:#}); quit with Ctrl+C or `pkill webwallpaper`");
            None
        }
    };

    let state = Rc::new(RefCell::new((app, screens)));
    glib::timeout_add_local(Duration::from_millis(200), {
        let state = state.clone();
        move || {
            let Some(tray) = &tray else {
                return glib::ControlFlow::Continue;
            };
            for action in tray.poll() {
                let (app, screens) = &mut *state.borrow_mut();
                match action {
                    Action::ShowTheme(id) => {
                        let url = app.switch_theme(id.as_deref());
                        tray.mark_current(app.current_theme_id());
                        for s in screens.iter() {
                            if let Err(err) = s.webview.load_url(&url) {
                                log::warn!("load failed: {err}");
                            }
                        }
                    }
                    Action::Reload => {
                        for s in screens.iter() {
                            let _ = s.webview.reload();
                        }
                    }
                    Action::OpenFolder => app.open_themes_folder(),
                    Action::Quit => {
                        for s in screens.iter() {
                            s.window.close();
                        }
                        gtk::main_quit();
                    }
                }
            }
            glib::ControlFlow::Continue
        }
    });

    // Ctrl+C / SIGTERM use the default handler: the compositor or X server
    // removes our windows when the process exits, so nothing is left behind.
    gtk::main();
    Ok(())
}
