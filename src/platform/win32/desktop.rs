//! Finding the layer between the desktop wallpaper and the desktop icons.
//!
//! Explorer's desktop is the `Progman` window. The icons live in a
//! `SHELLDLL_DefView` window. Sending Progman the undocumented message 0x052C
//! makes Explorer split the wallpaper into its own `WorkerW` window, and
//! anything placed between that `WorkerW` and the icons shows as wallpaper.
//! Where that `WorkerW` ends up depends on the Windows version:
//!
//! * **Classic** (Windows 10, Windows 11 before 24H2): the icons move into a
//!   top-level `WorkerW`, and the wallpaper `WorkerW` is the top-level window
//!   right behind it. We become a child of that wallpaper `WorkerW`.
//! * **Raised** (Windows 11 24H2 and later): the icons stay in `Progman` and
//!   the wallpaper `WorkerW` becomes a *child* of `Progman`, below the icons.
//!   We become a child of `Progman`, placed right under `SHELLDLL_DefView`.
//!   DWM only draws such a child when it is a layered window
//!   (`WS_EX_LAYERED` with alpha set *before* it's shown), which in turn only
//!   works for child windows when the exe's manifest declares Windows 8+
//!   support (see `windows/app.manifest`).
//!
//! This is the approach Lively Wallpaper and others settled on for 24H2; the
//! layout is detected from the window tree, not from the Windows version.

use std::fmt::Write as _;

use anyhow::{anyhow, Result};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, SendMessageTimeoutW, GWL_EXSTYLE,
    GWL_STYLE, SMTO_NORMAL,
};

/// Undocumented Progman message that creates the wallpaper `WorkerW`.
const SPAWN_WORKERW: u32 = 0x052C;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layout {
    Classic { workerw: HWND },
    Raised { progman: HWND, defview: HWND },
}

impl Layout {
    /// The window our wallpaper becomes a child of.
    pub fn parent(&self) -> HWND {
        match *self {
            Layout::Classic { workerw } => workerw,
            Layout::Raised { progman, .. } => progman,
        }
    }

    pub fn is_alive(&self) -> bool {
        match *self {
            Layout::Classic { workerw } => alive(workerw),
            Layout::Raised { progman, defview } => alive(progman) && alive(defview),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Layout::Classic { .. } => "classic",
            Layout::Raised { .. } => "raised (24H2+)",
        }
    }
}

fn alive(h: HWND) -> bool {
    unsafe { IsWindow(Some(h)).as_bool() }
}

fn find_child(parent: Option<HWND>, after: Option<HWND>, class: PCWSTR) -> Option<HWND> {
    unsafe { FindWindowExW(parent, after, class, PCWSTR::null()).ok() }
}

fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    r
}

fn area(r: &RECT) -> i64 {
    (r.right - r.left) as i64 * (r.bottom - r.top) as i64
}

/// Direct `WorkerW` children of `parent`, largest first (Explorer also keeps
/// tiny helper `WorkerW` windows around, which must not be mistaken for the wallpaper).
fn workerw_children(parent: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    let mut after = None;
    while let Some(h) = find_child(Some(parent), after, w!("WorkerW")) {
        out.push(h);
        after = Some(h);
    }
    out.sort_by_key(|h| -area(&rect_of(*h)));
    out
}

pub fn progman() -> Option<HWND> {
    unsafe { FindWindowW(w!("Progman"), PCWSTR::null()).ok() }
}

fn spawn_workerw(progman: HWND, wparam: usize, lparam: isize) {
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            progman,
            SPAWN_WORKERW,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_NORMAL,
            1000,
            Some(&mut result),
        );
    }
}

/// The top-level window that holds the icons in the classic layout.
fn toplevel_with_defview() -> Option<HWND> {
    unsafe extern "system" fn visit(h: HWND, out: LPARAM) -> BOOL {
        if find_child(Some(h), None, w!("SHELLDLL_DefView")).is_some() {
            *(out.0 as *mut Option<HWND>) = Some(h);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found: Option<HWND> = None;
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// Classic layout: the wallpaper `WorkerW` is the top-level window right after
/// the one holding the icons.
fn classic_workerw() -> Option<HWND> {
    let icons = toplevel_with_defview()?;
    find_child(None, Some(icons), w!("WorkerW"))
}

fn raised(progman: HWND) -> Option<Layout> {
    let defview = find_child(Some(progman), None, w!("SHELLDLL_DefView"))?;
    Some(Layout::Raised { progman, defview })
}

/// Works out where the wallpaper window should go. `mode` is `auto`, `classic` or `raised`.
pub fn find_layout(mode: &str) -> Result<Layout> {
    let progman = progman()
        .ok_or_else(|| anyhow!("the desktop (Progman) isn't there; is Explorer running?"))?;

    let icons_in_progman = find_child(Some(progman), None, w!("SHELLDLL_DefView")).is_some();
    let has_wallpaper_layer = !workerw_children(progman).is_empty();

    // On 24H2 an extra 0x052C can undo the layer Explorer already made, so only
    // ask for one when it isn't there yet.
    let already_raised = icons_in_progman && has_wallpaper_layer;
    if !(already_raised && mode != "classic") {
        spawn_workerw(progman, 0xD, 1);
    }

    if mode != "classic" {
        if let Some(layout) = raised(progman) {
            if mode == "raised" || !workerw_children(progman).is_empty() {
                return Ok(layout);
            }
        }
    }
    if let Some(workerw) = classic_workerw() {
        return Ok(Layout::Classic { workerw });
    }
    // Some older builds only react to the zero-argument form of the message.
    spawn_workerw(progman, 0, 0);
    if let Some(workerw) = classic_workerw() {
        return Ok(Layout::Classic { workerw });
    }
    // Icons still in Progman with no WorkerW at all: treat it like 24H2.
    if mode != "classic" {
        if let Some(layout) = raised(progman) {
            return Ok(layout);
        }
    }
    Err(anyhow!(
        "couldn't find the layer behind the desktop icons (mode {mode})"
    ))
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn describe(h: HWND) -> String {
    let r = rect_of(h);
    let (style, ex) = unsafe {
        (
            GetWindowLongPtrW(h, GWL_STYLE),
            GetWindowLongPtrW(h, GWL_EXSTYLE),
        )
    };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    format!(
        "{:#x} {:<20} {}x{} at {},{} style={:#x} ex={:#x} visible={} pid={}",
        h.0 as usize,
        class_name(h),
        r.right - r.left,
        r.bottom - r.top,
        r.left,
        r.top,
        style,
        ex,
        unsafe { IsWindowVisible(h).as_bool() },
        pid
    )
}

/// A readable dump of the desktop window tree, for bug reports (`--diagnose`).
pub fn diagnose_report() -> String {
    let mut out = String::new();
    let Some(progman) = progman() else {
        return "Progman not found (Explorer not running?)\n".into();
    };
    let _ = writeln!(out, "Before:");
    dump_tree(&mut out, progman);
    let layout = find_layout("auto");
    let _ = writeln!(out, "\nAfter asking Explorer for the wallpaper layer:");
    dump_tree(&mut out, progman);
    match layout {
        Ok(l) => {
            let _ = writeln!(
                out,
                "\nLayout: {}  parent: {}",
                l.name(),
                describe(l.parent())
            );
        }
        Err(e) => {
            let _ = writeln!(out, "\nLayout: none ({e})");
        }
    }
    out
}

fn dump_tree(out: &mut String, progman: HWND) {
    let _ = writeln!(out, "  Progman {}", describe(progman));
    let mut child = find_child(Some(progman), None, PCWSTR::null());
    while let Some(c) = child {
        let _ = writeln!(out, "    child {}", describe(c));
        child = find_child(Some(progman), Some(c), PCWSTR::null());
    }
    let mut top = find_child(None, None, w!("WorkerW"));
    while let Some(t) = top {
        let has_icons = find_child(Some(t), None, w!("SHELLDLL_DefView")).is_some();
        let _ = writeln!(
            out,
            "  top-level {}{}",
            describe(t),
            if has_icons { "  <- icons" } else { "" }
        );
        top = find_child(None, Some(t), w!("WorkerW"));
    }
}
