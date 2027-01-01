//! The programs running now, for the "running apps" picker in Settings.

use std::collections::HashMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

use super::pause;
use crate::pause_apps::{self, Found, RunningApp};

/// Apps the signed-in user is running, apart from this one. Reads every
/// program's file, so call it away from the main thread.
pub fn running_apps() -> Vec<RunningApp> {
    let windows_dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    pause_apps::choices(find(std::process::id()), &windows_dir)
}

fn find(skip: u32) -> Vec<Found> {
    // By process: the title of its topmost window that has one.
    let mut titles: HashMap<u32, String> = HashMap::new();
    for (hwnd, pid) in pause::open_windows() {
        // Asking our own windows would wait for the main thread.
        if pid == skip {
            continue;
        }
        let title = titles.entry(pid).or_default();
        if title.is_empty() {
            let mut buf = [0u16; 256];
            let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
            *title = String::from_utf16_lossy(&buf[..len]);
        }
    }
    let session = session_of(std::process::id());
    // Many processes share a program file; read each file once.
    let mut descriptions: HashMap<String, String> = HashMap::new();
    process_ids()
        .into_iter()
        .filter(|&pid| pid != skip && session_of(pid) == session)
        .filter_map(|pid| {
            let path = pause::exe_path(pid)?;
            let description = descriptions
                .entry(path.clone())
                .or_insert_with(|| description(&path).unwrap_or_default())
                .clone();
            let title = titles.remove(&pid);
            Some(Found {
                path,
                description,
                open: title.is_some(),
                title: title.unwrap_or_default(),
            })
        })
        .collect()
}

fn process_ids() -> Vec<u32> {
    let mut ids = vec![0u32; 1024];
    loop {
        let size = std::mem::size_of_val(ids.as_slice()) as u32;
        let mut used = 0u32;
        if let Err(err) = unsafe { EnumProcesses(ids.as_mut_ptr(), size, &mut used) } {
            log::warn!("couldn't list the running apps: {err}");
            return Vec::new();
        }
        if used < size {
            ids.truncate(used as usize / std::mem::size_of::<u32>());
            return ids;
        }
        ids.resize(ids.len() * 2, 0); // full, so there may be more
    }
}

/// Services and other people's programs run in other sessions.
fn session_of(pid: u32) -> Option<u32> {
    let mut session = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut session) }.ok()?;
    Some(session)
}

/// The "File description" in a program's properties, like "Google Chrome".
fn description(path: &str) -> Option<String> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let path = PCWSTR(path.as_ptr());
    let size = unsafe { GetFileVersionInfoSizeW(path, None) };
    if size == 0 {
        return None;
    }
    // u32s, because the data starts with aligned structures.
    let mut info = vec![0u32; size.div_ceil(4) as usize];
    unsafe { GetFileVersionInfoW(path, None, size, info.as_mut_ptr().cast()) }.ok()?;

    let query = |key: PCWSTR| {
        let mut value = std::ptr::null_mut();
        let mut len = 0u32;
        unsafe { VerQueryValueW(info.as_ptr().cast(), key, &mut value, &mut len) }
            .as_bool()
            .then_some((value as *const u16, len as usize))
            .filter(|(value, len)| !value.is_null() && *len > 0)
    };
    // The first language the program has: a language and a code page.
    let (lang, bytes) = query(w!("\\VarFileInfo\\Translation"))?;
    if bytes < 4 {
        return None;
    }
    let (lang, codepage) = unsafe { (*lang, *lang.add(1)) };
    let key: Vec<u16> = format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\FileDescription\0")
        .encode_utf16()
        .collect();
    let (text, chars) = query(PCWSTR(key.as_ptr()))?;
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, chars) });
    let text = text.split('\0').next().unwrap_or_default().trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_this_program_with_and_without_a_window() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, ShowWindow, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
            WS_OVERLAPPEDWINDOW,
        };
        let _alone = pause::TEST_WINDOWS.lock();
        let path = pause::exe_path(std::process::id()).unwrap();
        let me = |found: Vec<Found>| found.into_iter().find(|f| f.path == path);

        let before = me(find(0)).expect("running without a window");
        assert!(!before.open);

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Picker test \u{2713}"),
                WS_OVERLAPPEDWINDOW,
                50,
                50,
                320,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let during = me(find(0));
        let skipped = me(find(std::process::id()));
        unsafe { DestroyWindow(hwnd) }.unwrap();
        let during = during.expect("running with a window");
        assert!(during.open);
        assert_eq!(during.title, "Picker test \u{2713}");
        assert!(skipped.is_none(), "leaves itself out");
    }

    #[test]
    fn reads_the_name_in_a_program_file() {
        let explorer = format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap());
        assert_eq!(description(&explorer).as_deref(), Some("Windows Explorer"));
        assert_eq!(description(r"C:\no\such.exe"), None);
    }
}
