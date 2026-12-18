//! Themes in the WebWallpaper format: a folder holding a `<name>.theme`
//! descriptor plus the web page it points at.
//!
//! ```ini
//! [Theme]
//! Name=Ocean Waves
//! Description=Calming CSS-animated ocean gradient
//! Author=WebWallpaper
//! Version=1.0
//! Thumbnail=thumbnail.svg
//! Entry=index.html
//! ```
//!
//! This is the same format that webkit_wallpaper (Linux, Python) and the
//! webwallpaper-kde plugin use, so themes from the store work unchanged.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Folder name, used as the id in the config and on the command line.
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub version: String,
    pub thumbnail: String,
    /// Path of the start page, relative to `dir`, with `/` separators.
    pub entry: String,
    pub dir: PathBuf,
}

/// Where we look for themes, in order. The first one is where `--install` puts new themes.
pub fn theme_dirs() -> Vec<PathBuf> {
    let mut dirs_out = Vec::new();
    if let Some(data) = dirs::data_dir() {
        dirs_out.push(data.join("webwallpaper").join("themes"));
    }
    // Themes shipped next to the program (the release zip has a `themes` folder).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs_out.push(parent.join("themes"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Share themes with webkit_wallpaper and webwallpaper-kde.
        if let Some(data) = dirs::data_dir() {
            dirs_out.push(data.join("webkit_wallpaper").join("themes"));
        }
        dirs_out.push(PathBuf::from("/usr/share/webwallpaper/themes"));
        dirs_out.push(PathBuf::from("/usr/share/webkit_wallpaper/themes"));
    }
    dirs_out
}

pub fn user_theme_dir() -> PathBuf {
    theme_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("themes"))
}

/// Reads the `[Theme]` section of a `.theme` file. Returns `None` when the section is missing.
pub fn parse_theme_file(text: &str) -> Option<Vec<(String, String)>> {
    let mut in_theme = false;
    let mut found = false;
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_theme = line[1..line.len() - 1].trim().eq_ignore_ascii_case("theme");
            found |= in_theme;
            continue;
        }
        if in_theme {
            if let Some((k, v)) = line.split_once('=') {
                out.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    found.then_some(out)
}

/// Loads the theme in `dir`, if the folder holds a valid `.theme` file.
pub fn load_theme(dir: &Path) -> Option<Theme> {
    let id = dir.file_name()?.to_string_lossy().to_string();
    // Prefer `<folder>.theme`, as the other WebWallpaper apps do, then any `.theme` file.
    let preferred = dir.join(format!("{id}.theme"));
    let descriptor = if preferred.is_file() {
        preferred
    } else {
        let mut found: Vec<PathBuf> = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "theme"))
            .collect();
        found.sort();
        found.into_iter().next()?
    };
    let text = fs::read_to_string(&descriptor).ok()?;
    let fields = parse_theme_file(&text)?;
    let get = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let mut entry = get("Entry").replace('\\', "/");
    if entry.is_empty() {
        entry = "index.html".into();
    }
    if !is_safe_relative(Path::new(&entry)) {
        log::warn!("theme {id}: ignoring unsafe Entry {entry:?}");
        return None;
    }
    let name = get("Name");
    Some(Theme {
        name: if name.is_empty() { id.clone() } else { name },
        id,
        description: get("Description"),
        author: get("Author"),
        version: get("Version"),
        thumbnail: get("Thumbnail"),
        entry,
        dir: dir.to_path_buf(),
    })
}

/// All installed themes. When two folders have a theme with the same id,
/// the one found first wins (so a user's own copy beats a bundled one).
pub fn scan_themes() -> Vec<Theme> {
    scan_dirs(&theme_dirs())
}

pub fn scan_dirs(dirs_in: &[PathBuf]) -> Vec<Theme> {
    let mut seen = HashSet::new();
    let mut themes = Vec::new();
    for base in dirs_in {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        let mut folders: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .filter(|p| {
                !p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            })
            .collect();
        folders.sort();
        for folder in folders {
            if let Some(theme) = load_theme(&folder) {
                if seen.insert(theme.id.clone()) {
                    themes.push(theme);
                }
            }
        }
    }
    themes
}

pub fn find_theme(id: &str) -> Option<Theme> {
    scan_themes().into_iter().find(|t| t.id == id)
}

/// True for a relative path that stays inside its base folder.
pub fn is_safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Unpacks a theme `.zip` into `dest_root/<name>` and returns the installed theme.
/// Accepts zips with the files at the top level or inside one folder.
pub fn install_zip(zip_path: &Path, dest_root: &Path) -> Result<Theme> {
    let file =
        fs::File::open(zip_path).with_context(|| format!("can't open {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("not a valid zip file")?;

    let mut names = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let Some(path) = entry.enclosed_name() else {
            bail!(
                "zip entry {:?} points outside the theme folder",
                entry.name()
            );
        };
        let skip = path.components().any(|c| {
            let s = c.as_os_str().to_string_lossy();
            s == "__MACOSX" || s.starts_with('.')
        });
        if !skip {
            names.push((i, path, entry.is_dir()));
        }
    }
    let descriptor = names
        .iter()
        .filter(|(_, p, dir)| !dir && p.extension().is_some_and(|e| e == "theme"))
        .min_by_key(|(_, p, _)| p.components().count())
        .map(|(_, p, _)| p.clone())
        .ok_or_else(|| anyhow!("no .theme file in the zip"))?;

    // Strip the folder that holds the descriptor, e.g. "sakura/" in "sakura/sakura.theme".
    let prefix = descriptor
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let theme_name = descriptor
        .file_stem()
        .ok_or_else(|| anyhow!("bad .theme file name"))?
        .to_string_lossy()
        .to_string();
    if !is_safe_relative(Path::new(&theme_name)) {
        bail!("bad theme name {theme_name:?}");
    }

    let dest = dest_root.join(&theme_name);
    let tmp = dest_root.join(format!(".{theme_name}.installing"));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;

    for (i, path, is_dir) in &names {
        let Ok(rel) = path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = tmp.join(rel);
        if *is_dir {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut entry = archive.by_index(*i)?;
        let mut out = fs::File::create(&target)?;
        io::copy(&mut entry, &mut out)?;
    }

    // The descriptor must be named after the folder for the other WebWallpaper apps.
    let installed_descriptor = tmp.join(format!("{theme_name}.theme"));
    if !installed_descriptor.is_file() {
        bail!("theme descriptor missing after unpacking");
    }
    if load_theme(&tmp).is_none() {
        let _ = fs::remove_dir_all(&tmp);
        bail!("the .theme file has no [Theme] section");
    }
    if dest.exists() {
        fs::remove_dir_all(&dest).with_context(|| format!("can't replace {}", dest.display()))?;
    }
    fs::rename(&tmp, &dest)?;
    load_theme(&dest).ok_or_else(|| anyhow!("theme failed to load after install"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const SAMPLE: &str = "[Theme]\nName=Ocean Waves\nAuthor=WebWallpaper\nThumbnail=thumbnail.svg\nEntry=index.html\n";

    fn write_theme(dir: &Path, id: &str, body: &str) {
        let d = dir.join(id);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(format!("{id}.theme")), body).unwrap();
        fs::write(d.join("index.html"), "<html></html>").unwrap();
    }

    #[test]
    fn parses_theme_section_only() {
        let f = parse_theme_file("[Other]\nName=x\n[Theme]\nName = Sakura \n; comment\n").unwrap();
        assert_eq!(f, vec![("Name".into(), "Sakura".into())]);
        assert!(parse_theme_file("Name=x").is_none());
    }

    #[test]
    fn loads_and_scans_themes() {
        let tmp = tempfile::tempdir().unwrap();
        write_theme(tmp.path(), "ocean", SAMPLE);
        write_theme(tmp.path(), "bad", "no section");
        let themes = scan_dirs(&[tmp.path().to_path_buf()]);
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].id, "ocean");
        assert_eq!(themes[0].name, "Ocean Waves");
        assert_eq!(themes[0].entry, "index.html");
    }

    #[test]
    fn first_folder_wins_on_duplicate_ids() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        write_theme(a.path(), "ocean", "[Theme]\nName=Mine\n");
        write_theme(b.path(), "ocean", "[Theme]\nName=Bundled\n");
        let themes = scan_dirs(&[a.path().into(), b.path().into()]);
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].name, "Mine");
    }

    #[test]
    fn rejects_entry_outside_theme() {
        let tmp = tempfile::tempdir().unwrap();
        write_theme(tmp.path(), "evil", "[Theme]\nEntry=../../secret.html\n");
        assert!(load_theme(&tmp.path().join("evil")).is_none());
    }

    fn make_zip(files: &[(&str, &str)]) -> tempfile::NamedTempFile {
        let f = tempfile::NamedTempFile::new().unwrap();
        let mut zw = zip::ZipWriter::new(f.reopen().unwrap());
        let opts: zip::write::SimpleFileOptions = Default::default();
        for (name, body) in files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        f
    }

    #[test]
    fn installs_zip_with_wrapping_folder() {
        let z = make_zip(&[
            ("sakura/sakura.theme", SAMPLE),
            ("sakura/index.html", "<p>hi</p>"),
            ("sakura/css/style.css", "body{}"),
            ("__MACOSX/sakura/._index.html", "junk"),
        ]);
        let dest = tempfile::tempdir().unwrap();
        let theme = install_zip(z.path(), dest.path()).unwrap();
        assert_eq!(theme.id, "sakura");
        assert!(dest.path().join("sakura/css/style.css").is_file());
        assert!(!dest.path().join("__MACOSX").exists());
    }

    #[test]
    fn installs_flat_zip_and_replaces_old_copy() {
        let dest = tempfile::tempdir().unwrap();
        fs::create_dir_all(dest.path().join("ocean")).unwrap();
        fs::write(dest.path().join("ocean/old.txt"), "old").unwrap();
        let z = make_zip(&[("ocean.theme", SAMPLE), ("index.html", "x")]);
        install_zip(z.path(), dest.path()).unwrap();
        assert!(dest.path().join("ocean/index.html").is_file());
        assert!(!dest.path().join("ocean/old.txt").exists());
    }

    #[test]
    fn refuses_zip_without_descriptor() {
        let z = make_zip(&[("index.html", "x")]);
        let dest = tempfile::tempdir().unwrap();
        assert!(install_zip(z.path(), dest.path()).is_err());
    }
}
