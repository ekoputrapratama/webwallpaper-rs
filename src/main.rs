// Release builds on Windows run without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod autostart;
mod config;
mod content;
mod platform;
mod store;
mod themes;
mod tray;
mod ui;

use anyhow::{bail, Result};

use crate::config::Config;

const HELP: &str = "\
webwallpaper - a web page or WebGL theme as your desktop background

USAGE:
  webwallpaper                    Run with the saved settings (opens the
                                  window if it's already running)
  webwallpaper --open             Also open the theme store and settings window
  webwallpaper --theme <id>       Show an installed theme (and remember it)
  webwallpaper --url <address>    Show a web page (and remember it)
  webwallpaper --install <zip>    Install a theme .zip, then show it
  webwallpaper --list             List installed themes and where they live
  webwallpaper --diagnose         Print the desktop window layout (Windows)
  webwallpaper --windows-mode <auto|classic|raised>
                                  Force how the icon layer is found (Windows)
  webwallpaper --help

Set RUST_LOG=debug for detailed logs.
";

#[derive(Debug, Default, PartialEq)]
struct Args {
    theme: Option<String>,
    url: Option<String>,
    install: Option<String>,
    windows_mode: Option<String>,
    list: bool,
    open: bool,
    diagnose: bool,
    help: bool,
}

fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<Args> {
    let mut args = Args::default();
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .ok_or_else(|| anyhow::anyhow!("{name} needs a value"))
        };
        match a.as_str() {
            "--theme" | "-t" => args.theme = Some(value("--theme")?),
            "--url" | "-u" => args.url = Some(value("--url")?),
            "--install" | "-i" => args.install = Some(value("--install")?),
            "--windows-mode" => {
                let v = value("--windows-mode")?;
                if !["auto", "classic", "raised"].contains(&v.as_str()) {
                    bail!("--windows-mode must be auto, classic or raised");
                }
                args.windows_mode = Some(v);
            }
            "--list" | "-l" => args.list = true,
            "--open" | "--settings" => args.open = true,
            "--diagnose" => args.diagnose = true,
            "--help" | "-h" => args.help = true,
            other => bail!("unknown option {other:?} (try --help)"),
        }
    }
    Ok(args)
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if let Err(err) = real_main() {
        eprintln!("webwallpaper: {err:#}");
        platform::show_error(&format!("{err:#}"));
        std::process::exit(1);
    }
}

fn real_main() -> Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    if args.help {
        print!("{HELP}");
        return Ok(());
    }
    if args.diagnose {
        platform::diagnose();
        return Ok(());
    }
    // The first run opens the window, so people find the store and settings.
    let first_run = !config::config_path().exists();
    let mut cfg = Config::load();
    let mut changed = false;
    if let Some(zip) = &args.install {
        let dest = themes::user_theme_dir();
        std::fs::create_dir_all(&dest)?;
        let theme = themes::install_zip(std::path::Path::new(zip), &dest)?;
        log::info!("installed theme {} into {}", theme.id, theme.dir.display());
        cfg.theme = theme.id;
        cfg.url.clear();
        changed = true;
    }
    if let Some(id) = &args.theme {
        if themes::find_theme(id).is_none() {
            bail!("no installed theme called {id:?} (see --list)");
        }
        cfg.theme = id.clone();
        cfg.url.clear();
        changed = true;
    }
    if let Some(url) = &args.url {
        cfg.url = url.clone();
        changed = true;
    }
    if let Some(mode) = &args.windows_mode {
        cfg.windows_mode = mode.clone();
        changed = true;
    }
    if changed || first_run {
        if let Err(err) = cfg.save() {
            log::warn!("couldn't save settings: {err:#}");
        }
    }

    if args.list {
        for dir in themes::theme_dirs() {
            println!("# {}", dir.display());
        }
        for t in themes::scan_themes() {
            println!("{:<24} {}  ({})", t.id, t.name, t.dir.display());
        }
        return Ok(());
    }

    platform::run(app::App::new(cfg), args.open || first_run)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args> {
        parse_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_options() {
        let a = p(&["--theme", "sakura", "--windows-mode", "raised"]).unwrap();
        assert_eq!(a.theme.as_deref(), Some("sakura"));
        assert_eq!(a.windows_mode.as_deref(), Some("raised"));
        assert!(p(&["--windows-mode", "sideways"]).is_err());
        assert!(p(&["--url"]).is_err());
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["--open"]).unwrap().open);
    }
}
