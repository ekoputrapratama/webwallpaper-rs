//! The online theme store: the public `wallpapers` collection in Firestore that the
//! WebWallpaper website publishes, read through Firestore's REST API.
//!
//! The Firebase settings come from, in order: environment variables, a `.env` file
//! in the config folder (`%APPDATA%\webwallpaper\.env` or `~/.config/webwallpaper/.env`),
//! then values baked in at build time from the same variable names.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use serde_json::Value;

use crate::config;
use crate::themes::{self, Theme};

const FIRESTORE: &str = "https://firestore.googleapis.com/v1";
const COLLECTION: &str = "wallpapers";
const PAGE_SIZE: u32 = 50;
/// Theme downloads larger than this are refused.
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;
/// Written into a theme folder installed from the store, so we can tell which
/// catalog entry it came from.
pub const MARKER_FILE: &str = ".store.json";

#[derive(Debug, Clone, PartialEq)]
pub struct StoreConfig {
    pub api_key: String,
    pub project_id: String,
    pub database_id: String,
}

impl StoreConfig {
    /// `None` when the store isn't set up on this build or machine.
    pub fn load() -> Option<Self> {
        let file = read_env_file(&config::config_dir().join(".env"));
        let get = |keys: &[&str], baked: Option<&'static str>| -> String {
            for k in keys {
                if let Ok(v) = std::env::var(k) {
                    if !v.trim().is_empty() {
                        return v.trim().to_string();
                    }
                }
                if let Some(v) = file.get(*k) {
                    if !v.is_empty() {
                        return v.clone();
                    }
                }
            }
            baked.unwrap_or_default().trim().to_string()
        };
        let api_key = get(
            &["FIREBASE_API_KEY", "FIRESTORE_API_KEY"],
            option_env!("FIREBASE_API_KEY"),
        );
        let project_id = get(&["FIREBASE_PROJECT_ID"], option_env!("FIREBASE_PROJECT_ID"));
        let database_id = get(
            &["FIREBASE_DATABASE_ID"],
            option_env!("FIREBASE_DATABASE_ID"),
        );
        if api_key.is_empty() || project_id.is_empty() || project_id == "your-project-id" {
            return None;
        }
        Some(Self {
            api_key,
            project_id,
            database_id: if database_id.is_empty() {
                "(default)".into()
            } else {
                database_id
            },
        })
    }

    fn list_url(&self, page_token: Option<&str>) -> String {
        let enc = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
        let mut url = format!(
            "{}/projects/{}/databases/{}/documents/{COLLECTION}?pageSize={PAGE_SIZE}&key={}",
            firestore_base(),
            enc(&self.project_id),
            enc(&self.database_id),
            enc(&self.api_key)
        );
        if let Some(token) = page_token.filter(|t| !t.is_empty()) {
            url.push_str("&pageToken=");
            url.push_str(&enc(token));
        }
        url
    }
}

/// The Firestore REST address. `FIRESTORE_EMULATOR_HOST` (the standard Firebase
/// variable) points it at a local emulator for development.
fn firestore_base() -> String {
    match emulator_host() {
        Some(host) => format!("http://{host}/v1"),
        None => FIRESTORE.to_string(),
    }
}

fn emulator_host() -> Option<String> {
    std::env::var("FIRESTORE_EMULATOR_HOST")
        .ok()
        .filter(|h| !h.trim().is_empty())
}

/// Parses `KEY=value` lines, ignoring comments and surrounding quotes.
pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(v);
        out.insert(k.trim().to_string(), v.to_string());
    }
    out
}

fn read_env_file(path: &Path) -> HashMap<String, String> {
    fs::read_to_string(path)
        .map(|t| parse_env(&t))
        .unwrap_or_default()
}

/// One theme in the online catalog.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoreItem {
    /// Firestore document id.
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub tags: Vec<String>,
    pub thumbnail: String,
    pub download_url: String,
    pub donate_url: String,
    pub donate_label: String,
    pub downloads: i64,
    pub likes: i64,
}

/// Turns a Firestore typed value (`{"stringValue": "x"}` etc.) into plain JSON.
fn plain(v: &Value) -> Value {
    let Some(obj) = v.as_object() else {
        return Value::Null;
    };
    if let Some(s) = obj.get("stringValue") {
        return s.clone();
    }
    if let Some(s) = obj.get("integerValue") {
        // Firestore sends 64-bit integers as strings.
        return match s {
            Value::String(s) => s.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
            other => other.clone(),
        };
    }
    if let Some(d) = obj.get("doubleValue") {
        return d.clone();
    }
    if let Some(b) = obj.get("booleanValue") {
        return b.clone();
    }
    if let Some(t) = obj.get("timestampValue") {
        return t.clone();
    }
    if let Some(a) = obj.get("arrayValue") {
        let items = a
            .get("values")
            .and_then(Value::as_array)
            .map(|vs| vs.iter().map(plain).collect())
            .unwrap_or_default();
        return Value::Array(items);
    }
    Value::Null
}

fn http_url(s: &str) -> String {
    let s = s.trim();
    if s.starts_with("https://") || s.starts_with("http://") {
        s.to_string()
    } else {
        String::new()
    }
}

/// Reads one page of the `wallpapers` collection.
pub fn parse_page(doc: &Value) -> (Vec<StoreItem>, Option<String>) {
    let mut items = Vec::new();
    for d in doc
        .get("documents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let fields = d.get("fields").cloned().unwrap_or(Value::Null);
        let f = |key: &str| plain(fields.get(key).unwrap_or(&Value::Null));
        let s = |key: &str| f(key).as_str().unwrap_or_default().trim().to_string();
        let n = |key: &str| {
            let v = f(key);
            v.as_i64()
                .or_else(|| v.as_f64().map(|x| x as i64))
                .unwrap_or(0)
        };
        let item = StoreItem {
            id: d
                .get("name")
                .and_then(Value::as_str)
                .and_then(|n| n.rsplit('/').next())
                .unwrap_or_default()
                .to_string(),
            name: s("name"),
            description: s("description"),
            author: s("author"),
            tags: f("tags")
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str())
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            thumbnail: http_url(&s("thumbnail_url")),
            download_url: http_url(&s("wallpaper_url")),
            donate_url: http_url(&s("donation_url")),
            donate_label: s("donation_label"),
            downloads: n("downloads"),
            likes: n("likes"),
        };
        if !item.id.is_empty() && !item.name.is_empty() && !item.download_url.is_empty() {
            items.push(item);
        }
    }
    let next = doc
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    (items, next)
}

fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .user_agent(concat!("webwallpaper/", env!("CARGO_PKG_VERSION")));
    // Windows' own TLS, so certificates trusted by the system (and by
    // antivirus HTTPS scanning) work like they do in the browser.
    #[cfg(windows)]
    let config = config.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            // ureq's default is its own bundled root list, which schannel
            // rejects; use the certificates Windows itself trusts.
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    config.build().into()
}

/// Fetches one page of the catalog.
pub fn fetch_page(
    cfg: &StoreConfig,
    page_token: Option<&str>,
) -> Result<(Vec<StoreItem>, Option<String>)> {
    let mut resp = agent()
        .get(&cfg.list_url(page_token))
        .header("Accept", "application/json")
        .call()
        .map_err(|e| anyhow!("couldn't reach the theme store: {e}"))?;
    let text = resp
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_string()
        .context("couldn't read the theme store's answer")?;
    let doc: Value = serde_json::from_str(&text).context("the theme store sent bad data")?;
    Ok(parse_page(&doc))
}

/// Downloads `url` into `dest`, reporting `(received, total)` as it goes.
pub fn download(url: &str, dest: &Path, mut progress: impl FnMut(u64, Option<u64>)) -> Result<()> {
    let plain_http_ok = emulator_host().is_some() && url.starts_with("http://");
    if !url.starts_with("https://") && !plain_http_ok {
        bail!("refusing to download from a non-https address");
    }
    let mut resp = agent()
        .get(url)
        .call()
        .map_err(|e| anyhow!("download failed: {e}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if total.is_some_and(|t| t > MAX_DOWNLOAD) {
        bail!("the theme is too large to download");
    }
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    let mut out =
        fs::File::create(dest).with_context(|| format!("can't write {}", dest.display()))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let mut last = Instant::now();
    progress(0, total);
    loop {
        let n = reader.read(&mut buf).context("download interrupted")?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        received += n as u64;
        if last.elapsed() >= Duration::from_millis(120) {
            progress(received, total);
            last = Instant::now();
        }
    }
    out.flush()?;
    progress(received, total);
    Ok(())
}

/// Downloads a catalog theme and installs it into the user theme folder.
pub fn install(item: &StoreItem, progress: impl FnMut(u64, Option<u64>)) -> Result<Theme> {
    let root = themes::user_theme_dir();
    fs::create_dir_all(&root)?;
    let zip = root.join(format!(".download-{}.zip", slugify(&item.id)));
    let result =
        download(&item.download_url, &zip, progress).and_then(|_| themes::install_zip(&zip, &root));
    let _ = fs::remove_file(&zip);
    let theme = result?;
    let marker = serde_json::json!({ "id": item.id, "name": item.name });
    if let Err(err) = fs::write(theme.dir.join(MARKER_FILE), marker.to_string()) {
        log::warn!("couldn't record where {} came from: {err}", theme.id);
    }
    Ok(theme)
}

/// Catalog id -> installed theme id, for themes installed from the store.
pub fn installed_from_store(themes: &[Theme]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for t in themes {
        let Ok(text) = fs::read_to_string(t.dir.join(MARKER_FILE)) else {
            continue;
        };
        if let Some(id) = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
        {
            out.entry(id).or_insert_with(|| t.id.clone());
        }
    }
    out
}

/// Lowercase, with runs of anything but a-z and 0-9 turned into one `-`
/// (the same rule the website and webwallpaper-kde use for folder names).
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "theme".into()
    } else {
        out
    }
}

/// Where a store theme with this catalog entry is installed, if it is.
pub fn find_installed(
    item_id: &str,
    item_name: &str,
    by_marker: &HashMap<String, String>,
    installed: &[Theme],
) -> Option<String> {
    if let Some(id) = by_marker.get(item_id) {
        return Some(id.clone());
    }
    let slug = slugify(item_name);
    installed
        .iter()
        .find(|t| t.id == slug || t.name.eq_ignore_ascii_case(item_name.trim()))
        .map(|t| t.id.clone())
}

/// A user-installed theme folder (never one shipped with the app or the system).
pub fn removable_dir(theme: &Theme) -> Option<PathBuf> {
    let root = themes::user_theme_dir().canonicalize().ok()?;
    let dir = theme.dir.canonicalize().ok()?;
    (dir.parent() == Some(root.as_path())).then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_firestore_page() {
        let doc = serde_json::json!({
            "documents": [
                {
                    "name": "projects/p/databases/(default)/documents/wallpapers/abc123",
                    "fields": {
                        "name": {"stringValue": "Rainy Petals"},
                        "author": {"stringValue": "Ana"},
                        "description": {"stringValue": "Soft rain"},
                        "tags": {"arrayValue": {"values": [{"stringValue": "rain"}, {"stringValue": " "}]}},
                        "thumbnail_url": {"stringValue": "https://img/x.gif"},
                        "wallpaper_url": {"stringValue": "https://files/x.zip"},
                        "donation_url": {"stringValue": "javascript:alert(1)"},
                        "downloads": {"integerValue": "42"}
                    }
                },
                { "name": "x/wallpapers/nozip", "fields": {"name": {"stringValue": "No zip"}} }
            ],
            "nextPageToken": "tok"
        });
        let (items, next) = parse_page(&doc);
        assert_eq!(next.as_deref(), Some("tok"));
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.id, "abc123");
        assert_eq!(it.tags, vec!["rain".to_string()]);
        assert_eq!(it.downloads, 42);
        assert_eq!(it.likes, 0);
        assert_eq!(it.donate_url, "", "only http(s) links are kept");
        assert_eq!(parse_page(&serde_json::json!({})).0.len(), 0);
    }

    #[test]
    fn slugs_match_the_website() {
        assert_eq!(slugify("Rainy Petals!"), "rainy-petals");
        assert_eq!(slugify("  --Ocean__Waves 2-- "), "ocean-waves-2");
        assert_eq!(slugify("!!!"), "theme");
    }

    #[test]
    fn env_files() {
        let env = parse_env(
            "# c\nFIREBASE_API_KEY=\"abc\"\nexport FIREBASE_PROJECT_ID = 'p1'\nbad line\n",
        );
        assert_eq!(env["FIREBASE_API_KEY"], "abc");
        assert_eq!(env["FIREBASE_PROJECT_ID"], "p1");
        assert_eq!(env.len(), 2);
    }

    #[test]
    fn matches_installed_themes() {
        let tmp = tempfile::tempdir().unwrap();
        let theme = |id: &str, name: &str| Theme {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            author: String::new(),
            version: String::new(),
            thumbnail: String::new(),
            entry: "index.html".into(),
            dir: tmp.path().join(id),
        };
        let a = theme("sakura_v2", "Sakura");
        let b = theme("rainy-petals", "Rainy Petals");
        fs::create_dir_all(&a.dir).unwrap();
        fs::write(
            a.dir.join(MARKER_FILE),
            r#"{"id":"doc9","name":"Sakura Night"}"#,
        )
        .unwrap();
        let installed = vec![a, b];
        let by_marker = installed_from_store(&installed);
        assert_eq!(by_marker.get("doc9").map(String::as_str), Some("sakura_v2"));
        let find = |id: &str, name: &str| find_installed(id, name, &by_marker, &installed);
        assert_eq!(find("doc9", "Sakura Night").as_deref(), Some("sakura_v2"));
        assert_eq!(
            find("doc2", "Rainy Petals").as_deref(),
            Some("rainy-petals")
        );
        assert_eq!(find("doc3", "Neon City"), None);
    }

    #[test]
    fn list_url_is_encoded() {
        let cfg = StoreConfig {
            api_key: "k&x".into(),
            project_id: "proj".into(),
            database_id: "(default)".into(),
        };
        let url = cfg.list_url(Some("a/b"));
        assert!(url.contains("/projects/proj/databases/%28default%29/documents/wallpapers?"));
        assert!(url.contains("key=k%26x"));
        assert!(url.ends_with("pageToken=a%2Fb"));
    }
}
