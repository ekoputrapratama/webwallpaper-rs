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
        if !cfg.url.trim().is_empty() {
            return Content::Url(cfg.url.trim().to_string());
        }
        if !cfg.theme.is_empty() {
            match themes::find_theme(&cfg.theme) {
                Some(t) => return Content::Theme(t),
                None => log::warn!("theme {:?} isn't installed, showing the demo", cfg.theme),
            }
        }
        Content::Demo
    }

    pub fn label(&self) -> String {
        match self {
            Content::Url(u) => u.clone(),
            Content::Theme(t) => t.name.clone(),
            Content::Demo => "Demo".into(),
        }
    }

    /// The address to load in the web view.
    pub fn start_url(&self) -> String {
        match self {
            Content::Url(u) => u.clone(),
            Content::Theme(t) => protocol_url(&t.entry),
            Content::Demo => protocol_url("index.html"),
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
pub fn protocol_url(path: &str) -> String {
    scheme_url(PROTOCOL, path)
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

/// Shared by every web view, so switching theme from the tray needs no rebuild.
#[derive(Clone)]
pub struct Server {
    root: Arc<RwLock<Root>>,
}

impl Server {
    pub fn new(content: &Content) -> Self {
        Self {
            root: Arc::new(RwLock::new(content.root())),
        }
    }

    pub fn set_content(&self, content: &Content) {
        *self.root.write().unwrap() = content.root();
    }

    pub fn handle(&self, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
        let root = self.root.read().unwrap().clone();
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
        server.set_content(&Content::Theme(theme));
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
