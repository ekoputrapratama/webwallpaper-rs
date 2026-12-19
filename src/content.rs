//! What the wallpaper shows, and the `wallpaper://` protocol that serves theme files.
//!
//! Themes are served through a custom protocol instead of `file://` URLs, so pages
//! get a normal origin: `fetch()`, ES modules and WebGL texture loads work the same
//! way they do on the website.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use percent_encoding::percent_decode_str;
use wry::http::{header, Request, Response, StatusCode};

use crate::config::Config;
use crate::themes::{self, Theme};

pub const PROTOCOL: &str = "wallpaper";

/// The built-in page shown when no theme or address is set.
pub const DEMO_HTML: &str = include_str!("../assets/demo.html");

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Url(String),
    Theme(Theme),
    Demo,
}

impl Content {
    /// Picks what to show from the config. A theme that's no longer installed falls back to the demo.
    pub fn from_config(cfg: &Config) -> Self {
        Self::from_choice(&cfg.url, &cfg.theme).unwrap_or(Content::Demo)
    }

    /// What screen `index` shows: its own choice, or else the main one.
    pub fn for_screen(cfg: &Config, index: usize) -> Self {
        cfg.screens
            .get(index)
            .filter(|s| s.is_set())
            .and_then(|s| {
                if s.demo {
                    Some(Content::Demo)
                } else {
                    Self::from_choice(&s.url, &s.theme)
                }
            })
            .unwrap_or_else(|| Self::from_config(cfg))
    }

    fn from_choice(url: &str, theme: &str) -> Option<Self> {
        if !url.trim().is_empty() {
            return Some(Content::Url(url.trim().to_string()));
        }
        if !theme.is_empty() {
            match themes::find_theme(theme) {
                Some(t) => return Some(Content::Theme(t)),
                None => log::warn!("theme {theme:?} isn't installed, showing the demo"),
            }
        }
        None
    }

    pub fn label(&self) -> String {
        match self {
            Content::Url(u) => u.clone(),
            Content::Theme(t) => t.name.clone(),
            Content::Demo => "Demo".into(),
        }
    }

    /// The address to load in screen `index`'s web view. Each screen gets its
    /// own host (`s0.localhost`, `s1.localhost`, ...) so they can show different themes.
    pub fn start_url(&self, index: usize) -> String {
        match self {
            Content::Url(u) => u.clone(),
            Content::Theme(t) => screen_url(index, &t.entry),
            Content::Demo => screen_url(index, "index.html"),
        }
    }

    fn root(&self) -> Root {
        match self {
            Content::Theme(t) => Root::Dir(t.dir.clone()),
            _ => Root::Demo,
        }
    }
}

/// URL of `path` inside the served theme, in the form each platform's web view expects.
#[cfg(test)]
pub fn protocol_url(path: &str) -> String {
    scheme_url(PROTOCOL, path)
}

/// URL of `path` inside what screen `index` shows.
pub fn screen_url(index: usize, path: &str) -> String {
    let path = path.trim_start_matches('/');
    if cfg!(windows) {
        format!("http://{PROTOCOL}.s{index}.localhost/{path}")
    } else {
        format!("{PROTOCOL}://s{index}.localhost/{path}")
    }
}

/// The screen a request is for, from its host (`s1.localhost` -> 1).
fn screen_of(host: Option<&str>) -> Option<usize> {
    host?
        .strip_suffix(".localhost")?
        .strip_prefix('s')?
        .parse()
        .ok()
}

/// URL of `path` under any of our custom protocols.
pub fn scheme_url(scheme: &str, path: &str) -> String {
    let path = path.trim_start_matches('/');
    if cfg!(windows) {
        // WebView2 maps custom protocols to http://<name>.<host>/
        format!("http://{scheme}.localhost/{path}")
    } else {
        format!("{scheme}://localhost/{path}")
    }
}

#[derive(Debug, Clone)]
enum Root {
    Dir(PathBuf),
    Demo,
}

#[derive(Debug, Clone)]
struct Roots {
    /// For `localhost` and screens without an entry.
    main: Root,
    screens: Vec<Root>,
}

/// Shared by every web view, so switching theme from the tray needs no rebuild.
/// Requests are routed by host: `s1.localhost` is screen 1.
#[derive(Clone)]
pub struct Server {
    roots: Arc<RwLock<Roots>>,
}

impl Server {
    pub fn new(content: &Content) -> Self {
        Self {
            roots: Arc::new(RwLock::new(Roots {
                main: content.root(),
                screens: Vec::new(),
            })),
        }
    }

    /// Sets the main content and what each screen shows.
    pub fn set_contents(&self, main: &Content, screens: &[Content]) {
        *self.roots.write().unwrap() = Roots {
            main: main.root(),
            screens: screens.iter().map(Content::root).collect(),
        };
    }

    pub fn handle(&self, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let root = {
            let roots = self.roots.read().unwrap();
            screen_of(request.uri().host())
                .and_then(|i| roots.screens.get(i))
                .unwrap_or(&roots.main)
                .clone()
        };
        let path = request.uri().path().to_string();
        match root {
            Root::Demo => match path.trim_start_matches('/') {
                "" | "index.html" => {
                    respond(StatusCode::OK, "text/html", DEMO_HTML.as_bytes().to_vec())
                }
                _ => not_found(),
            },
            Root::Dir(dir) => match resolve(&dir, &path) {
                Some(file) => match fs::read(&file) {
                    Ok(bytes) => {
                        let mime = mime_guess::from_path(&file).first_or_octet_stream();
                        respond(StatusCode::OK, mime.as_ref(), bytes)
                    }
                    Err(_) => not_found(),
                },
                None => not_found(),
            },
        }
    }
}

/// Maps a request path to a file inside `root`, refusing anything that escapes it.
pub fn resolve(root: &Path, request_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(request_path).decode_utf8().ok()?;
    let rel = decoded.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let rel_path = Path::new(rel);
    if !themes::is_safe_relative(rel_path) {
        return None;
    }
    let full = root.join(rel_path);
    let canon_root = root.canonicalize().ok()?;
    let canon = full.canonicalize().ok()?;
    (canon.starts_with(&canon_root) && canon.is_file()).then_some(canon)
}

pub(crate) fn respond(
    status: StatusCode,
    mime: &str,
    body: Vec<u8>,
) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        // Themes switch under the same URL, so nothing may be cached.
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(Cow::Owned(body))
        .unwrap()
}

pub(crate) fn not_found() -> Response<Cow<'static, [u8]>> {
    respond(StatusCode::NOT_FOUND, "text/plain", b"not found".to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_stays_inside_root() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("css")).unwrap();
        fs::write(tmp.path().join("index.html"), "x").unwrap();
        fs::write(tmp.path().join("css/a b.css"), "x").unwrap();
        assert!(resolve(tmp.path(), "/").is_some());
        assert!(resolve(tmp.path(), "/css/a%20b.css").is_some());
        assert!(resolve(tmp.path(), "/../etc/passwd").is_none());
        assert!(resolve(tmp.path(), "/%2e%2e/secret").is_none());
        assert!(resolve(tmp.path(), "/missing.js").is_none());
    }

    #[test]
    fn serves_demo_and_theme_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("index.html"), "<b>theme</b>").unwrap();
        let server = Server::new(&Content::Demo);
        let req = |p: &str| {
            Request::builder()
                .uri(protocol_url(p))
                .body(Vec::new())
                .unwrap()
        };
        assert_eq!(server.handle(req("index.html")).status(), StatusCode::OK);

        let theme = Theme {
            id: "t".into(),
            name: "T".into(),
            description: String::new(),
            author: String::new(),
            version: String::new(),
            thumbnail: String::new(),
            entry: "index.html".into(),
            dir: tmp.path().to_path_buf(),
        };
        server.set_contents(&Content::Theme(theme.clone()), &[]);
        let resp = server.handle(req("index.html"));
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(&resp.body()[..], b"<b>theme</b>");
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "text/html");
        assert_eq!(
            server.handle(req("nope.js")).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn routes_each_screen_to_its_own_content() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("index.html"), "<b>theme</b>").unwrap();
        let theme = Theme {
            id: "t".into(),
            name: "T".into(),
            description: String::new(),
            author: String::new(),
            version: String::new(),
            thumbnail: String::new(),
            entry: "index.html".into(),
            dir: tmp.path().to_path_buf(),
        };
        let server = Server::new(&Content::Demo);
        server.set_contents(&Content::Demo, &[Content::Demo, Content::Theme(theme)]);
        let get = |i: usize| {
            let req = Request::builder()
                .uri(screen_url(i, "index.html").replace("http://wallpaper.", "wallpaper://"))
                .body(Vec::new())
                .unwrap();
            server.handle(req).body().to_vec()
        };
        assert_eq!(get(1), b"<b>theme</b>");
        assert_eq!(get(0), DEMO_HTML.as_bytes());
        assert_eq!(
            get(5),
            DEMO_HTML.as_bytes(),
            "unknown screens show the main content"
        );
        assert_eq!(screen_of(Some("s12.localhost")), Some(12));
        assert_eq!(screen_of(Some("localhost")), None);
    }

    #[test]
    fn screens_follow_the_main_choice_unless_set() {
        use crate::config::ScreenConfig;
        let cfg = Config {
            url: "https://main.example".into(),
            screens: vec![
                ScreenConfig::default(),
                ScreenConfig {
                    demo: true,
                    ..Default::default()
                },
                ScreenConfig {
                    url: "https://two.example".into(),
                    ..Default::default()
                },
                ScreenConfig {
                    theme: "not-installed".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let main = Content::Url("https://main.example".into());
        assert_eq!(Content::for_screen(&cfg, 0), main);
        assert_eq!(Content::for_screen(&cfg, 1), Content::Demo);
        assert_eq!(
            Content::for_screen(&cfg, 2),
            Content::Url("https://two.example".into())
        );
        assert_eq!(
            Content::for_screen(&cfg, 3),
            main,
            "missing themes fall back"
        );
        assert_eq!(Content::for_screen(&cfg, 9), main);
        assert!(Content::Demo
            .start_url(1)
            .contains("s1.localhost/index.html"));
    }

    #[test]
    fn url_wins_over_theme() {
        let cfg = Config {
            url: " https://example.com ".into(),
            theme: "x".into(),
            ..Default::default()
        };
        assert_eq!(
            Content::from_config(&cfg),
            Content::Url("https://example.com".into())
        );
        assert_eq!(Content::from_config(&Config::default()), Content::Demo);
    }
}
