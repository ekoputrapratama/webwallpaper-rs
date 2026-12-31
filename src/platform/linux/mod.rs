//! Linux: one GTK window per monitor with a WebKitGTK view inside.
//!
//! - Wayland (KDE Plasma 6, Hyprland, Sway, COSMIC, wlroots): a layer-shell surface
//!   on the background layer, under every window and the desktop icons.
//! - X11: a window marked as the desktop (`_NET_WM_WINDOW_TYPE_DESKTOP`), which
//!   window managers keep below everything else.
//! - GNOME on Wayland doesn't offer layer-shell to apps, so it isn't supported yet.
//!
//! Plus the WebWallpaper window (theme store and settings), opened from the tray.

mod layer_shell;

use std::cell::RefCell;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use webkit2gtk::WebViewExt;
use wry::{
    NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix,
};

use self::layer_shell::LayerShell;
use crate::app::App;
use crate::content::{self, PROTOCOL};
use crate::tray::{Action, Tray};
use crate::ui::{self, Effect, Ui, UI_PROTOCOL};

/// Set by the single-instance socket when another copy asks for the window.
static OPEN_REQUESTED: AtomicBool = AtomicBool::new(false);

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

/// Nothing pauses the wallpaper on Linux, so there's nothing to choose from.
pub fn running_apps() -> Vec<crate::pause_apps::RunningApp> {
    Vec::new()
}

struct Screen {
    window: gtk::Window,
    webview: WebView,
}

struct AppWindow {
    window: gtk::Window,
    webview: WebView,
}

struct State {
    app: App,
    ui: Ui,
    screens: Vec<Screen>,
    tray: Option<Tray>,
    window: Option<AppWindow>,
    /// The window gets its own context, so its protocol can be registered once
    /// and reused every time the window opens.
    window_context: &'static mut WebContext,
    window_protocol_registered: bool,
    ipc: Rc<RefCell<Vec<String>>>,
    close_requested: Rc<RefCell<bool>>,
}

fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("webwallpaper.sock"),
        None => std::env::temp_dir().join(format!(
            "webwallpaper-{}.sock",
            std::env::var("USER").unwrap_or_default()
        )),
    }
}

/// Becomes the only running copy. Returns false when another copy is running
/// (it has been asked to open its window).
/// Returns false when another copy runs; unless `background`, asks it to open its window.
fn claim_single_instance(background: bool) -> bool {
    let path = socket_path();
    if let Ok(mut other) = UnixStream::connect(&path) {
        if !background {
            let _ = other.write_all(b"open\n");
        }
        return false;
    }
    let _ = std::fs::remove_file(&path); // left behind by a crash
    match UnixListener::bind(&path) {
        Ok(listener) => {
            std::thread::spawn(move || {
                for mut conn in listener.incoming().flatten() {
                    // Only an "open" line asks for the window; a bare connection
                    // (a sign-in start finding us already running) doesn't.
                    let mut buf = [0u8; 5];
                    if std::io::Read::read_exact(&mut conn, &mut buf).is_ok() && &buf == b"open\n" {
                        OPEN_REQUESTED.store(true, Ordering::SeqCst);
                    }
                }
            });
        }
        Err(err) => log::warn!("single-instance socket unavailable: {err}"),
    }
    true
}

pub fn run(app: App, open_window: bool, background: bool) -> Result<()> {
    if !claim_single_instance(background) {
        if background {
            log::info!("already running; nothing to do for a sign-in start");
        } else {
            log::info!("already running; asked it to open its window");
        }
        return Ok(());
    }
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

    // Number screens left to right, as the window's screen picker shows them.
    let mut monitors: Vec<gdk::Monitor> = (0..display.n_monitors())
        .filter_map(|i| display.monitor(i))
        .collect();
    monitors.sort_by_key(|m| (m.geometry().x(), m.geometry().y()));
    let mut app = app;
    app.set_monitors(
        monitors
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let g = m.geometry();
                format!("Screen {} · {}×{}", i + 1, g.width(), g.height())
            })
            .collect(),
    );

    let mut screens = Vec::new();
    for (i, monitor) in monitors.iter().enumerate() {
        let geom = monitor.geometry();
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("WebWallpaper");
        window.set_decorated(false);
        window.set_skip_taskbar_hint(true);
        window.set_skip_pager_hint(true);
        window.set_accept_focus(false);

        if let Some(layer) = &layer {
            layer.make_background(&window, monitor)?;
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
            .with_url(app.screen_url(i))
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
        if app.config.mute {
            webview.webview().set_is_muted(true);
        }
        if app.config.zoom != 1.0 {
            let _ = webview.zoom(app.config.zoom);
        }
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

    let window_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("webwallpaper")
        .join("webkit-window");
    let state = Rc::new(RefCell::new(State {
        app,
        // Results are picked up by the timer below, so no wake-up is needed.
        ui: Ui::new(Arc::new(|| {})),
        screens,
        tray,
        window: None,
        window_context: Box::leak(Box::new(WebContext::new(Some(window_dir)))),
        window_protocol_registered: false,
        ipc: Rc::new(RefCell::new(Vec::new())),
        close_requested: Rc::new(RefCell::new(false)),
    }));
    if open_window {
        state.borrow_mut().open_window();
    }

    glib::timeout_add_local(Duration::from_millis(100), {
        let state = state.clone();
        move || {
            // Busy means a dialog is running its own loop inside a handler.
            let Ok(mut st) = state.try_borrow_mut() else {
                return glib::ControlFlow::Continue;
            };
            if st.tick() {
                gtk::main_quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        }
    });

    // Ctrl+C / SIGTERM use the default handler: the compositor or X server
    // removes our windows when the process exits, so nothing is left behind.
    gtk::main();
    let _ = std::fs::remove_file(socket_path());
    Ok(())
}

impl State {
    /// Runs every 100 ms. Returns true when the app should quit.
    fn tick(&mut self) -> bool {
        let actions = self.tray.as_ref().map(Tray::poll).unwrap_or_default();
        for action in actions {
            match action {
                Action::OpenWindow => self.open_window(),
                Action::ShowTheme(id) => {
                    self.app.switch_theme(None, id.as_deref());
                    if let Some(tray) = &self.tray {
                        tray.mark_current(&self.app);
                    }
                    let state = self.ui.state(&self.app);
                    self.apply(vec![Effect::Load(None), state]);
                }
                Action::Reload => self.apply(vec![Effect::Reload]),
                Action::OpenFolder => self.app.open_themes_folder(),
                Action::Quit => {
                    self.close_window();
                    for s in &self.screens {
                        s.window.close();
                    }
                    return true;
                }
            }
        }
        if OPEN_REQUESTED.swap(false, Ordering::SeqCst) {
            self.open_window();
        }
        if std::mem::take(&mut *self.close_requested.borrow_mut()) {
            self.close_window();
        }
        let bodies = std::mem::take(&mut *self.ipc.borrow_mut());
        let mut effects = Vec::new();
        for body in &bodies {
            effects.extend(self.ui.handle(&mut self.app, body));
        }
        effects.extend(self.ui.poll(&mut self.app));
        self.apply(effects);
        false
    }

    fn open_window(&mut self) {
        if let Some(w) = &self.window {
            w.window.present();
            return;
        }
        match self.create_window() {
            Ok(w) => self.window = Some(w),
            Err(err) => log::warn!("{err:#}"),
        }
    }

    fn create_window(&mut self) -> Result<AppWindow> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("WebWallpaper");
        window.set_icon(Some(&app_icon()));
        window.set_default_size(1100, 760);
        window.set_size_request(640, 480);
        window.set_position(gtk::WindowPosition::Center);
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&container);
        window.connect_delete_event({
            let flag = self.close_requested.clone();
            move |_, _| {
                *flag.borrow_mut() = true;
                glib::Propagation::Stop
            }
        });

        let ipc = self.ipc.clone();
        let origin = content::scheme_url(UI_PROTOCOL, "");
        let mut builder = WebViewBuilder::new_with_web_context(self.window_context)
            .with_url(ui::url())
            .with_background_color((23, 23, 27, 255))
            .with_devtools(cfg!(debug_assertions))
            .with_ipc_handler(move |req| ipc.borrow_mut().push(req.into_body()))
            // The page never leaves itself; links open in the browser through the app.
            .with_navigation_handler(move |url| url.starts_with(&origin))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny);
        if !self.window_protocol_registered {
            builder = builder
                .with_custom_protocol(UI_PROTOCOL.into(), |_id, req| ui::handle_request(req));
        }
        let webview = builder
            .build_gtk(&container)
            .context("couldn't create the window's web view")?;
        self.window_protocol_registered = true;
        window.show_all();
        window.present();
        Ok(AppWindow { window, webview })
    }

    fn close_window(&mut self) {
        if let Some(w) = self.window.take() {
            drop(w.webview);
            // SAFETY: nothing else holds on to the window once it's taken out of state.
            unsafe { w.window.destroy() };
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        let mut queue: std::collections::VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Load(target) => {
                    for (i, s) in self.screens.iter().enumerate() {
                        if target.is_none_or(|t| t == i) {
                            if let Err(err) = s.webview.load_url(&self.app.screen_url(i)) {
                                log::warn!("load failed: {err}");
                            }
                        }
                    }
                }
                Effect::Reload => {
                    for s in &self.screens {
                        let _ = s.webview.reload();
                    }
                }
                Effect::Mute(m) => {
                    for s in &self.screens {
                        s.webview.webview().set_is_muted(m);
                    }
                }
                Effect::Zoom(z) => {
                    for s in &self.screens {
                        let _ = s.webview.zoom(z);
                    }
                }
                // Only Windows has more than one way to find the desktop layer.
                Effect::Rebuild => {}
                Effect::Send(msg) => {
                    if let Some(w) = &self.window {
                        let _ = w.webview.evaluate_script(&ui::script_for(&msg));
                    }
                }
                Effect::TrayChanged => {
                    if let Some(tray) = &mut self.tray {
                        if let Err(err) = tray.refresh(&self.app) {
                            log::warn!("couldn't update the tray menu: {err:#}");
                        }
                    }
                }
                Effect::PickZip => {
                    let path = pick_zip(self.window.as_ref().map(|w| &w.window));
                    queue.extend(self.ui.zip_picked(&mut self.app, path));
                }
            }
        }
    }
}

fn app_icon() -> gtk::gdk_pixbuf::Pixbuf {
    const ICON_64: &[u8] = include_bytes!("../../../assets/icon-64.rgba");
    gtk::gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from_static(ICON_64),
        gtk::gdk_pixbuf::Colorspace::Rgb,
        true,
        8,
        64,
        64,
        64 * 4,
    )
}

/// Asks for a theme .zip with the desktop's file chooser.
fn pick_zip(parent: Option<&gtk::Window>) -> Option<PathBuf> {
    let dialog = gtk::FileChooserNative::new(
        Some("Install a WebWallpaper theme"),
        parent,
        gtk::FileChooserAction::Open,
        Some("Install"),
        Some("Cancel"),
    );
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Theme files (*.zip)"));
    filter.add_pattern("*.zip");
    filter.add_pattern("*.ZIP");
    dialog.add_filter(filter);
    let path = (dialog.run() == gtk::ResponseType::Accept)
        .then(|| dialog.filename())
        .flatten();
    dialog.destroy();
    path
}
