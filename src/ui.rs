//! The WebWallpaper window: browse and install themes from the online store,
//! manage installed themes, and change settings.
//!
//! The window is a web page (`assets/app.html`) in a normal app window. It talks
//! to us with `window.ipc.postMessage(JSON)`, and we answer by calling
//! `window.__ww.receive(message)`. This module holds the logic; the platform
//! code owns the window and carries out the returned [`Effect`]s.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use wry::http::{Request, Response, StatusCode};

use crate::app::App;
use crate::autostart;
use crate::content::{self, Content};
use crate::pause_apps::{self, RunningApp};
use crate::platform;
use crate::store::{self, StoreConfig, StoreItem};
use crate::themes::{self, Theme};

pub const UI_PROTOCOL: &str = "wwui";
const APP_HTML: &str = include_str!("../assets/app.html");

/// What the platform code has to do after a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Load what the app says a screen shows: one screen, or all (`None`).
    Load(Option<usize>),
    Reload,
    Mute(bool),
    Zoom(f64),
    /// Tear down and rebuild the wallpaper windows (layout mode changed).
    Rebuild,
    /// Send a message to the window's page.
    Send(Value),
    /// The installed themes or the current one changed.
    TrayChanged,
    /// Ask the user for a theme .zip and call [`Ui::zip_picked`].
    PickZip,
}

/// Results coming back from background work.
enum Job {
    Catalog {
        append: bool,
        result: Result<(Vec<StoreItem>, Option<String>)>,
    },
    Progress {
        id: String,
        received: u64,
        total: Option<u64>,
    },
    Installed {
        id: String,
        result: Result<Theme>,
    },
    RunningApps(Vec<RunningApp>),
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Ui {
    tx: Sender<Job>,
    rx: Receiver<Job>,
    wake: Waker,
    /// Everything the catalog has shown so far, by document id.
    catalog: HashMap<String, StoreItem>,
    installing: HashSet<String>,
    /// The screen a theme picked from a file goes on (`None` = all).
    zip_screen: Option<usize>,
}

pub fn url() -> String {
    content::scheme_url(UI_PROTOCOL, "index.html")
}

/// Serves the window's page and the thumbnails of installed themes.
/// The app icon, shown in the window's header.
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

pub fn handle_request(request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    if path == "/" || path == "/index.html" {
        return content::respond(StatusCode::OK, "text/html", APP_HTML.as_bytes().to_vec());
    }
    if path == "/icon.png" {
        return content::respond(StatusCode::OK, "image/png", APP_ICON_PNG.to_vec());
    }
    if let Some(id) = path.strip_prefix("/thumb/") {
        let id = percent_decode_str(id).decode_utf8_lossy().to_string();
        if let Some(theme) = themes::find_theme(&id) {
            if !theme.thumbnail.is_empty() {
                if let Some(file) = content::resolve(&theme.dir, &theme.thumbnail) {
                    if let Ok(bytes) = fs::read(&file) {
                        let mime = mime_guess::from_path(&file).first_or_octet_stream();
                        return content::respond(StatusCode::OK, mime.as_ref(), bytes);
                    }
                }
            }
        }
    }
    content::not_found()
}

/// JavaScript that delivers `msg` to the page.
pub fn script_for(msg: &Value) -> String {
    format!("window.__ww && window.__ww.receive({msg});")
}

impl Ui {
    /// `wake` is called from worker threads when results are waiting for [`Ui::poll`].
    pub fn new(wake: Waker) -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            wake,
            catalog: HashMap::new(),
            installing: HashSet::new(),
            zip_screen: None,
        }
    }

    /// Handles one message from the page.
    pub fn handle(&mut self, app: &mut App, body: &str) -> Vec<Effect> {
        match self.try_handle(app, body) {
            Ok(effects) => effects,
            Err(err) => vec![toast(&format!("{err:#}"), true)],
        }
    }

    fn try_handle(&mut self, app: &mut App, body: &str) -> Result<Vec<Effect>> {
        let msg: Value = serde_json::from_str(body)?;
        let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or_default();
        let str_arg = |key: &str| msg.get(key).and_then(Value::as_str).unwrap_or_default();
        // Which screen an action is for; missing or null means every screen.
        let screen = match msg.get("screen").and_then(Value::as_u64) {
            Some(i) if (i as usize) < app.monitors.len().max(1) => Some(i as usize),
            Some(_) => bail!("that screen isn't connected any more"),
            None => None,
        };
        let mut out = Vec::new();
        match cmd {
            "ready" => out.push(self.state(app)),
            "catalog" => self.fetch_catalog(msg.get("pageToken").and_then(Value::as_str)),
            "install" => {
                let id = str_arg("id");
                let item = self
                    .catalog
                    .get(id)
                    .cloned()
                    .ok_or_else(|| anyhow!("that theme isn't in the store list any more"))?;
                if self.installing.insert(item.id.clone()) {
                    self.start_install(item);
                }
            }
            "apply" => {
                let id = msg.get("theme").and_then(Value::as_str);
                if let Some(id) = id {
                    if themes::find_theme(id).is_none() {
                        bail!("that theme isn't installed any more");
                    }
                }
                app.switch_theme(screen, id);
                out.extend([Effect::Load(screen), Effect::TrayChanged, self.state(app)]);
            }
            "remove" => {
                out.extend(self.remove(app, str_arg("theme"))?);
            }
            "installZip" => {
                self.zip_screen = screen;
                out.push(Effect::PickZip);
            }
            "resetScreen" => {
                let i = screen.ok_or_else(|| anyhow!("pick a screen first"))?;
                app.reset_screen(i);
                out.extend([Effect::Load(Some(i)), self.state(app)]);
            }
            "showUrl" => {
                let url = str_arg("url").trim().to_string();
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    bail!("enter an address that starts with https:// or http://");
                }
                app.show_url(screen, &url);
                out.extend([Effect::Load(screen), Effect::TrayChanged, self.state(app)]);
            }
            "setting" => {
                let value = msg.get("value").cloned().unwrap_or(Value::Null);
                out.extend(self.change_setting(app, str_arg("key"), &value)?);
                out.push(self.state(app));
            }
            "runningApps" => self.list_running_apps(),
            "addPauseApp" => {
                pause_apps::add(&mut app.config.pause_apps, str_arg("name"))?;
                app.config.save()?;
                out.push(self.state(app));
            }
            "removePauseApp" => {
                pause_apps::remove(&mut app.config.pause_apps, str_arg("name"));
                app.config.save()?;
                out.push(self.state(app));
            }
            "reload" => out.push(Effect::Reload),
            "openFolder" => app.open_themes_folder(),
            "openUrl" => open_url(str_arg("url"))?,
            other => bail!("unknown request {other:?}"),
        }
        Ok(out)
    }

    fn change_setting(&mut self, app: &mut App, key: &str, value: &Value) -> Result<Vec<Effect>> {
        let flag = || {
            value
                .as_bool()
                .ok_or_else(|| anyhow!("{key} needs true or false"))
        };
        let mut out = Vec::new();
        match key {
            "mute" => {
                app.config.mute = flag()?;
                out.push(Effect::Mute(app.config.mute));
            }
            "pauseFullscreen" => app.config.pause_fullscreen = flag()?,
            "pauseIdle" => app.config.pause_idle = flag()?,
            "zoom" => {
                let z = value
                    .as_f64()
                    .ok_or_else(|| anyhow!("zoom needs a number"))?;
                app.config.zoom = (z.clamp(0.25, 3.0) * 100.0).round() / 100.0;
                out.push(Effect::Zoom(app.config.zoom));
            }
            "startAtLogin" => {
                autostart::set(flag()?)?;
                return Ok(out); // stored by the system, not in our config
            }
            "windowsMode" => {
                let mode = value.as_str().unwrap_or_default();
                if !["auto", "classic", "raised"].contains(&mode) {
                    bail!("unknown desktop layer mode {mode:?}");
                }
                if app.config.windows_mode != mode {
                    app.config.windows_mode = mode.to_string();
                    out.push(Effect::Rebuild);
                }
            }
            other => bail!("unknown setting {other:?}"),
        }
        app.config.save()?;
        Ok(out)
    }

    fn remove(&mut self, app: &mut App, id: &str) -> Result<Vec<Effect>> {
        let theme = themes::find_theme(id).ok_or_else(|| anyhow!("that theme isn't installed"))?;
        let dir = store::removable_dir(&theme)
            .ok_or_else(|| anyhow!("{} came with the app and can't be removed here", theme.name))?;
        let mut out = Vec::new();
        if app.forget_theme(&theme.id) {
            out.push(Effect::Load(None));
        }
        fs::remove_dir_all(&dir).map_err(|e| anyhow!("couldn't remove {}: {e}", theme.name))?;
        log::info!("removed theme {} ({})", theme.id, dir.display());
        out.extend([
            Effect::TrayChanged,
            self.state(app),
            toast(&format!("Removed {}", theme.name), false),
        ]);
        Ok(out)
    }

    /// The user picked a theme zip (or cancelled).
    pub fn zip_picked(&mut self, app: &mut App, path: Option<PathBuf>) -> Vec<Effect> {
        let Some(path) = path else {
            return Vec::new();
        };
        let dest = themes::user_theme_dir();
        let result = fs::create_dir_all(&dest)
            .map_err(anyhow::Error::from)
            .and_then(|_| themes::install_zip(&path, &dest));
        match result {
            Ok(theme) => {
                log::info!("installed {} from {}", theme.id, path.display());
                let screen = self.zip_screen.take();
                app.switch_theme(screen, Some(&theme.id));
                vec![
                    Effect::Load(screen),
                    Effect::TrayChanged,
                    self.state(app),
                    toast(
                        &format!("Installed {} and set it as your wallpaper", theme.name),
                        false,
                    ),
                ]
            }
            Err(err) => vec![toast(&format!("Couldn't install that file: {err:#}"), true)],
        }
    }

    fn fetch_catalog(&self, page_token: Option<&str>) {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        let token = page_token.map(str::to_string);
        std::thread::spawn(move || {
            let result = match StoreConfig::load() {
                Some(cfg) => store::fetch_page(&cfg, token.as_deref()),
                None => Err(anyhow!("not-configured")),
            };
            let _ = tx.send(Job::Catalog {
                append: token.is_some(),
                result,
            });
            wake();
        });
    }

    fn list_running_apps(&self) {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Job::RunningApps(platform::running_apps()));
            wake();
        });
    }

    fn start_install(&self, item: StoreItem) {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let id = item.id.clone();
            let progress_tx = tx.clone();
            let progress_wake = wake.clone();
            let result = store::install(&item, |received, total| {
                let _ = progress_tx.send(Job::Progress {
                    id: id.clone(),
                    received,
                    total,
                });
                progress_wake();
            });
            let _ = tx.send(Job::Installed { id, result });
            wake();
        });
    }

    /// Collects finished background work.
    pub fn poll(&mut self, app: &mut App) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut latest_progress: HashMap<String, (u64, Option<u64>)> = HashMap::new();
        while let Ok(job) = self.rx.try_recv() {
            match job {
                Job::Progress {
                    id,
                    received,
                    total,
                } => {
                    latest_progress.insert(id, (received, total));
                }
                Job::Catalog { append, result } => match result {
                    Ok((items, next)) => {
                        for it in &items {
                            self.catalog.insert(it.id.clone(), it.clone());
                        }
                        out.push(Effect::Send(json!({
                            "type": "catalog",
                            "append": append,
                            "items": items,
                            "next": next,
                        })));
                        out.push(self.state(app));
                    }
                    Err(err) => {
                        let not_configured = err.to_string() == "not-configured";
                        out.push(Effect::Send(json!({
                            "type": "catalogError",
                            "notConfigured": not_configured,
                            "message": format!("{err:#}"),
                        })));
                    }
                },
                Job::RunningApps(apps) => {
                    out.push(Effect::Send(json!({"type": "runningApps", "apps": apps})));
                }
                Job::Installed { id, result } => {
                    self.installing.remove(&id);
                    latest_progress.remove(&id);
                    match result {
                        Ok(theme) => {
                            log::info!("installed {} from the store", theme.id);
                            out.push(Effect::Send(json!({
                                "type": "installed", "id": id, "theme": theme.id,
                            })));
                            out.push(Effect::TrayChanged);
                            out.push(self.state(app));
                            out.push(toast(&format!("Installed {}", theme.name), false));
                        }
                        Err(err) => {
                            log::warn!("install failed: {err:#}");
                            out.push(Effect::Send(json!({
                                "type": "installFailed", "id": id,
                            })));
                            out.push(toast(&format!("Couldn't install: {err:#}"), true));
                        }
                    }
                }
            }
        }
        for (id, (received, total)) in latest_progress {
            out.push(Effect::Send(json!({
                "type": "progress", "id": id, "received": received, "total": total,
            })));
        }
        out
    }

    /// Everything the page shows about the current state.
    pub fn state(&self, app: &App) -> Effect {
        let installed = themes::scan_themes();
        let by_marker = store::installed_from_store(&installed);
        let store_installed: HashMap<&str, String> = self
            .catalog
            .values()
            .filter_map(|it| {
                store::find_installed(&it.id, &it.name, &by_marker, &installed)
                    .map(|t| (it.id.as_str(), t))
            })
            .collect();
        let list: Vec<Value> = installed
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "name": t.name,
                    "author": t.author,
                    "description": t.description,
                    "thumb": !t.thumbnail.is_empty(),
                    "removable": store::removable_dir(t).is_some(),
                })
            })
            .collect();
        let describe = |c: &Content| match c {
            Content::Theme(t) => json!({"kind": "theme", "id": t.id, "label": t.name}),
            Content::Url(u) => json!({"kind": "url", "url": u, "label": u}),
            Content::Demo => json!({"kind": "demo", "label": "Demo"}),
        };
        let current = describe(&app.content);
        let screens: Vec<Value> = app
            .monitors
            .iter()
            .enumerate()
            .map(|(i, label)| {
                json!({
                    "label": label,
                    "custom": app.screen_is_custom(i),
                    "current": describe(&app.screen_content(i)),
                })
            })
            .collect();
        Effect::Send(json!({
            "type": "state",
            "platform": if cfg!(windows) { "windows" } else { "linux" },
            "version": env!("CARGO_PKG_VERSION"),
            "storeReady": StoreConfig::load().is_some(),
            "current": current,
            "screens": screens,
            "installed": list,
            "storeInstalled": store_installed,
            "installing": self.installing.iter().collect::<Vec<_>>(),
            "settings": {
                "mute": app.config.mute,
                "pauseFullscreen": app.config.pause_fullscreen,
                "pauseIdle": app.config.pause_idle,
                "pauseApps": app.config.pause_apps,
                "zoom": app.config.zoom,
                "startAtLogin": autostart::is_enabled(),
                "windowsMode": app.config.windows_mode,
                "url": app.config.url,
            },
            "themesDir": themes::user_theme_dir().display().to_string(),
            "configDir": crate::config::config_dir().display().to_string(),
        }))
    }
}

fn toast(text: &str, error: bool) -> Effect {
    Effect::Send(json!({"type": "toast", "text": text, "error": error}))
}

/// Opens an http(s) link in the default browser.
pub fn open_url(url: &str) -> Result<()> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(['\n', '\r']) {
        bail!("not a web link");
    }
    #[cfg(windows)]
    let result = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(not(windows))]
    let result = std::process::Command::new("xdg-open").arg(url).spawn();
    result
        .map(|_| ())
        .map_err(|e| anyhow!("couldn't open the link: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn sends(effects: &[Effect], kind: &str) -> bool {
        effects
            .iter()
            .any(|e| matches!(e, Effect::Send(v) if v["type"] == kind))
    }

    #[test]
    fn rejects_bad_requests_with_a_message() {
        let mut ui = Ui::new(Arc::new(|| {}));
        let mut app = App::new(Config::default());
        assert!(sends(&ui.handle(&mut app, "not json"), "toast"));
        assert!(sends(
            &ui.handle(&mut app, r#"{"cmd":"install","id":"nope"}"#),
            "toast"
        ));
        assert!(sends(
            &ui.handle(&mut app, r#"{"cmd":"showUrl","url":"file:///etc/passwd"}"#),
            "toast"
        ));
        assert!(sends(
            &ui.handle(&mut app, r#"{"cmd":"openUrl","url":"javascript:alert(1)"}"#),
            "toast"
        ));
        assert!(sends(
            &ui.handle(
                &mut app,
                r#"{"cmd":"setting","key":"windowsMode","value":"sideways"}"#
            ),
            "toast"
        ));
        assert!(sends(
            &ui.handle(&mut app, r#"{"cmd":"addPauseApp","name":"EDEN"}"#),
            "toast"
        ));
        assert_eq!(app.config, Config::default());
    }

    #[test]
    fn ready_sends_state() {
        let mut ui = Ui::new(Arc::new(|| {}));
        let mut app = App::new(Config::default());
        let out = ui.handle(&mut app, r#"{"cmd":"ready"}"#);
        assert!(sends(&out, "state"));
        let Effect::Send(state) = &out[0] else {
            panic!("no state")
        };
        assert_eq!(
            state["settings"]["pauseApps"],
            json!(["fritchii.exe", "eden.exe"])
        );
        assert_eq!(
            ui.handle(&mut app, r#"{"cmd":"installZip"}"#),
            vec![Effect::PickZip]
        );
    }

    #[test]
    fn running_apps_come_back_after_a_wake() {
        let (tx, rx) = channel();
        let mut ui = Ui::new(Arc::new(move || tx.send(()).unwrap()));
        let mut app = App::new(Config::default());
        assert_eq!(ui.handle(&mut app, r#"{"cmd":"runningApps"}"#), vec![]);
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        assert!(sends(&ui.poll(&mut app), "runningApps"));
    }

    #[test]
    fn serves_the_page() {
        let req = Request::builder().uri(url()).body(Vec::new()).unwrap();
        let resp = handle_request(req);
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(std::str::from_utf8(resp.body()).unwrap().contains("__ww"));
        let icon = url().replace("index.html", "icon.png");
        let resp = handle_request(Request::builder().uri(icon).body(Vec::new()).unwrap());
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.body().starts_with(b"\x89PNG"));
    }
}
