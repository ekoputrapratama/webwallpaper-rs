//! The "Pause while these apps are open" list: program file names like
//! `eden.exe`, matched without caring about upper or lower case.

use anyhow::{bail, Result};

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

#[cfg(test)]
mod tests {
    use super::*;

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
