//! The "Pause while these apps are open" list: program file names like
//! `eden.exe`, matched without caring about upper or lower case.

use std::collections::BTreeMap;

use anyhow::{bail, Result};
use serde::Serialize;

/// On the list until the user changes it: two Nintendo Switch emulators.
pub fn defaults() -> Vec<String> {
    ["fritchii.exe", "eden.exe"].map(String::from).to_vec()
}

/// Adds what the user typed: a program's name, with or without `.exe`, or its
/// full path.
pub fn add(list: &mut Vec<String>, typed: &str) -> Result<()> {
    let name = file_name(typed)?;
    if contains(list, &name) {
        bail!("{name} is already on the list");
    }
    list.push(name);
    Ok(())
}

pub fn remove(list: &mut Vec<String>, name: &str) {
    list.retain(|app| !same(app, name));
}

pub fn contains(list: &[String], exe: &str) -> bool {
    list.iter().any(|app| same(app, exe))
}

/// Windows file names don't care about case.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn file_name(typed: &str) -> Result<String> {
    let path = typed.trim().trim_matches('"');
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default().trim();
    let has_exe = name.to_lowercase().ends_with(".exe");
    let stem = if has_exe {
        &name[..name.len() - 4]
    } else {
        name
    };
    if stem.is_empty() {
        bail!("enter the app's program name, like eden.exe");
    }
    if name.contains(|c: char| c.is_control() || "<>:\"|?*".contains(c)) {
        bail!("{name:?} can't be a program name; it should look like eden.exe");
    }
    Ok(if has_exe {
        name.to_string()
    } else {
        format!("{name}.exe")
    })
}

/// Not worth offering: Windows shows these all the time, or runs them for
/// other apps.
const NOT_APPS: [&str; 3] = [
    "explorer.exe",
    "applicationframehost.exe",
    "msedgewebview2.exe",
];

/// A running program, as found on the system.
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Found {
    /// Full path of the program file.
    pub path: String,
    /// The name its maker gave it, like "Google Chrome"; may be empty.
    pub description: String,
    /// The title of one of its windows; may be empty.
    pub title: String,
    /// Whether it has a window, so it would pause the wallpaper right now.
    pub open: bool,
}

/// One choice in the "running apps" picker.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunningApp {
    pub exe: String,
    pub name: String,
    pub title: String,
    pub open: bool,
}

/// Turns the running programs into the picker's choices: each program once,
/// the ones with a window first. Programs that are part of Windows
/// (`windows_dir`) are only offered while they have a window.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn choices(found: Vec<Found>, windows_dir: &str) -> Vec<RunningApp> {
    let windows_dir = format!("{}\\", windows_dir.to_lowercase().trim_end_matches('\\'));
    let mut apps: BTreeMap<String, RunningApp> = BTreeMap::new();
    for f in found {
        let exe = f.path.rsplit('\\').next().unwrap_or_default();
        let key = exe.to_lowercase();
        let windows_part = f.path.to_lowercase().starts_with(&windows_dir);
        if !key.ends_with(".exe") || NOT_APPS.contains(&key.as_str()) || (windows_part && !f.open) {
            continue;
        }
        let app = apps.entry(key).or_insert_with(|| RunningApp {
            exe: exe.to_string(),
            name: match f.description.trim() {
                "" => exe
                    .rsplit_once('.')
                    .map_or(exe, |(stem, _)| stem)
                    .to_string(),
                name => name.to_string(),
            },
            title: String::new(),
            open: false,
        });
        app.open |= f.open;
        if app.title.is_empty() {
            app.title = f.title;
        }
    }
    let mut apps: Vec<RunningApp> = apps.into_values().collect();
    apps.sort_by_key(|a| (!a.open, a.name.to_lowercase()));
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(path: &str, description: &str, title: &str, open: bool) -> Found {
        Found {
            path: path.into(),
            description: description.into(),
            title: title.into(),
            open,
        }
    }

    fn exes(found: Vec<Found>) -> Vec<String> {
        choices(found, r"C:\Windows")
            .into_iter()
            .map(|a| a.exe)
            .collect()
    }

    #[test]
    fn choices_list_open_apps_first_then_by_name() {
        let got = choices(
            vec![
                found(r"C:\Apps\zed.exe", "", "", false),
                found(r"C:\Apps\steam.exe", "Steam", "", false),
                found(r"D:\emu\fritchii.exe", "", "Fritchii | v6.5", true),
                found(r"D:\emu\eden.exe", "Eden", "Eden", true),
            ],
            r"C:\Windows",
        );
        let names: Vec<_> = got.iter().map(|a| (a.name.as_str(), a.open)).collect();
        assert_eq!(
            names,
            [
                ("Eden", true),
                ("fritchii", true), // no name from its maker
                ("Steam", false),
                ("zed", false),
            ]
        );
        assert_eq!(got[1].exe, "fritchii.exe");
        assert_eq!(got[1].title, "Fritchii | v6.5");
    }

    #[test]
    fn choices_show_a_program_once_with_its_window() {
        let got = choices(
            vec![
                found(r"C:\Apps\chrome.exe", "Google Chrome", "", false),
                found(r"C:\Apps\chrome.exe", "Google Chrome", "", true),
                found(r"C:\Apps\Chrome.exe", "Google Chrome", "News", true),
                found(r"C:\Apps\chrome.exe", "Google Chrome", "Mail", true),
            ],
            r"C:\Windows",
        );
        assert_eq!(got.len(), 1);
        assert!(got[0].open);
        assert_eq!(got[0].title, "News");
    }

    #[test]
    fn choices_leave_out_windows_own_parts() {
        assert_eq!(
            exes(vec![
                found(r"C:\Windows\System32\svchost.exe", "", "", false),
                found(r"c:\windows\System32\RuntimeBroker.exe", "", "", false),
                // Windows' own programs count when they're really open...
                found(r"C:\Windows\System32\mmc.exe", "", "Disk Management", true),
                // ...but these always have a window, whatever you do.
                found(r"C:\Windows\explorer.exe", "", "Program Manager", true),
                found(
                    r"C:\Windows\System32\ApplicationFrameHost.exe",
                    "",
                    "Calculator",
                    true
                ),
                found(r"C:\Edge\msedgewebview2.exe", "", "", false),
                found(r"C:\Windows.old\game.exe", "", "", false),
                // The list only takes .exe names.
                found(r"C:\Tools\agent", "", "", false),
            ]),
            ["mmc.exe", "game.exe"]
        );
    }

    fn added(typed: &str) -> Vec<String> {
        let mut list = Vec::new();
        add(&mut list, typed).unwrap();
        list
    }

    #[test]
    fn starts_with_fritchii_and_eden() {
        assert_eq!(defaults(), ["fritchii.exe", "eden.exe"]);
    }

    #[test]
    fn accepts_a_name_with_or_without_exe() {
        assert_eq!(added("Cemu.exe"), ["Cemu.exe"]);
        assert_eq!(added("  Cemu "), ["Cemu.exe"]);
        assert_eq!(added("Cemu 2.0"), ["Cemu 2.0.exe"]);
        assert_eq!(added("CEMU.EXE"), ["CEMU.EXE"]);
    }

    #[test]
    fn accepts_a_pasted_path() {
        // What "Copy as path" in File Explorer gives.
        assert_eq!(added(r#""C:\Games\Cemu\Cemu.exe""#), ["Cemu.exe"]);
        assert_eq!(added("D:/emu/ryujinx.exe"), ["ryujinx.exe"]);
    }

    #[test]
    fn refuses_what_cannot_be_a_program_name() {
        for bad in [
            "",
            "   ",
            "\"\"",
            r"C:\Games\",
            ".exe",
            "what?",
            "a|b",
            "a\nb",
        ] {
            let mut list = defaults();
            assert!(add(&mut list, bad).is_err(), "{bad:?}");
            assert_eq!(list, defaults());
        }
    }

    #[test]
    fn refuses_an_app_already_listed() {
        let mut list = vec!["eden.exe".to_string()];
        assert!(add(&mut list, "Eden").is_err());
        assert_eq!(list, ["eden.exe"]);
    }

    #[test]
    fn removes_and_matches_in_any_case() {
        let mut list = vec!["eden.exe".to_string(), "Cemu.exe".to_string()];
        assert!(contains(&list, "Eden.exe"));
        assert!(contains(&list, "cemu.EXE"));
        assert!(!contains(&list, "eden-cli.exe"));
        remove(&mut list, "EDEN.exe");
        assert_eq!(list, ["Cemu.exe"]);
    }
}
