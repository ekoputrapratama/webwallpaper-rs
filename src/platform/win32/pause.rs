//! Pausing a screen's wallpaper while a full-screen app covers it, or while an
//! app on the user's list is open.
//!
//! A paused screen shows a still picture of its wallpaper painted by our host
//! window, while the web view is hidden and suspended so it uses no CPU or GPU.
//! The picture comes from WebView2's CapturePreview (a spare one is kept, so
//! pausing needn't wait), or from PrintWindow when WebView2 sends none. It is
//! also saved to the temp folder. The user's Windows wallpaper setting is never
//! touched.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_3, COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
};
use webview2_com::{CapturePreviewCompletedHandler, TrySuspendCompletedHandler};
use windows::core::{Interface, BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    SHCreateMemStream, SHQueryUserNotificationState, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetClientRect, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, PW_RENDERFULLCONTENT,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use wry::{WebView, WebViewExtWindows};

use crate::pause_apps;

/// Where one screen's wallpaper stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    Live,
    /// Waiting for the picture before hiding the web view, since this tick.
    Capturing(u32),
    Paused,
}

struct Snapshot {
    bitmap: HBITMAP,
    width: i32,
    height: i32,
}

thread_local! {
    /// The still picture each paused host window paints, by HWND.
    static SNAPSHOTS: RefCell<HashMap<isize, Snapshot>> = RefCell::new(HashMap::new());
}

/// A window that hides a whole screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cover {
    /// What it is, for the log: the program and window class.
    pub what: String,
}

/// For each screen in `monitors` order, the app window that fills it, if any.
///
/// Every visible app window counts, not only the active one, so a video left
/// full screen on one monitor still pauses that monitor while you work on the
/// other one.
pub fn covered_screens(monitors: &[RECT]) -> Vec<Option<Cover>> {
    // Exclusive full-screen games and presentations: pause everything.
    if let Ok(state) = unsafe { SHQueryUserNotificationState() } {
        if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
            let what = Cover {
                what: "a full-screen game or presentation".into(),
            };
            return vec![Some(what); monitors.len()];
        }
    }
    let mut out = vec![None; monitors.len()];
    for (hwnd, rect) in app_windows() {
        for (slot, m) in out.iter_mut().zip(monitors) {
            if slot.is_none() && covers(&rect, m) {
                *slot = Some(Cover {
                    what: describe(hwnd),
                });
            }
        }
    }
    out
}

/// True when `rect` fills `monitor`, give or take a couple of pixels.
pub fn covers(rect: &RECT, monitor: &RECT) -> bool {
    const SLACK: i32 = 2;
    rect.left <= monitor.left + SLACK
        && rect.top <= monitor.top + SLACK
        && rect.right >= monitor.right - SLACK
        && rect.bottom >= monitor.bottom - SLACK
}

/// Visible, normal app windows of other programs, with their rectangles.
fn app_windows() -> Vec<(HWND, RECT)> {
    unsafe extern "system" fn visit(hwnd: HWND, out: LPARAM) -> BOOL {
        if let Some(rect) = unsafe { app_window_rect(hwnd) } {
            unsafe { (*(out.0 as *mut Vec<(HWND, RECT)>)).push((hwnd, rect)) };
        }
        BOOL(1)
    }
    let mut out: Vec<(HWND, RECT)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// The window's rectangle, if it's a normal app window that can hide the wallpaper.
unsafe fn app_window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None; // our own windows
        }
        // Overlays (game bars, screen recorders) are see-through or tool windows.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return None;
        }
        // The desktop and the taskbar cover the screen but aren't apps.
        if matches!(
            class_name(hwnd).as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return None; // on another virtual desktop, or a suspended UWP app
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        Some(rect)
    }
}

/// The first app on `list` that has a window open, by its program file name.
///
/// Any normal window counts, minimized or on another virtual desktop too. A
/// program with no window, like one that only sits in the tray, doesn't, or an
/// app that starts with Windows would keep the wallpaper paused all day.
pub fn open_app(list: &[String]) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let pids: BTreeSet<u32> = open_windows().into_iter().map(|(_, pid)| pid).collect();
    pids.into_iter()
        .filter_map(exe_name)
        .find(|exe| pause_apps::contains(list, exe))
}

/// Every window that makes its app count as open, topmost first, with the id
/// of the process it belongs to.
pub fn open_windows() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn visit(hwnd: HWND, out: LPARAM) -> BOOL {
        if unsafe { is_open_window(hwnd) } {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            unsafe { (*(out.0 as *mut Vec<(HWND, u32)>)).push((hwnd, pid)) };
        }
        BOOL(1)
    }
    let mut out: Vec<(HWND, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// True for a window its app shows the user, even if it's minimized.
unsafe fn is_open_window(hwnd: HWND) -> bool {
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
            // Store apps leave one of these behind after they're closed.
            && class_name(hwnd) != "Windows.UI.Core.CoreWindow"
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut class = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    String::from_utf16_lossy(&class[..len])
}

/// "chrome.exe (Chrome_WidgetWin_1)", for the log.
fn describe(hwnd: HWND) -> String {
    let class = class_name(hwnd);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let exe = exe_name(pid).unwrap_or_else(|| format!("process {pid}"));
    format!("{exe} ({class})")
}

/// The file name of a running program, like "chrome.exe".
fn exe_name(pid: u32) -> Option<String> {
    exe_path(pid)?.rsplit('\\').next().map(str::to_string)
}

/// The full path of a running program. `None` for system processes.
pub fn exe_path(pid: u32) -> Option<String> {
    // Longer than MAX_PATH, for programs in deep folders.
    let mut buf = [0u16; 2048];
    let mut len = buf.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let got = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        got.ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Starts taking a picture of the web view; `done` gets the PNG (or `None`).
pub fn capture(webview: &WebView, done: impl FnOnce(Option<Vec<u8>>) + 'static) -> Result<()> {
    let stream = unsafe { SHCreateMemStream(None) }.ok_or_else(|| anyhow!("no memory stream"))?;
    let read_back = stream.clone();
    let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
        done(result.ok().and_then(|_| read_stream(&read_back).ok()));
        Ok(())
    }));
    unsafe {
        webview
            .webview()
            .CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
            .context("CapturePreview failed")
    }
}

fn read_stream(stream: &IStream) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 256 * 1024];
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        loop {
            let mut read = 0u32;
            stream
                .Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read))
                .ok()?;
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
    }
    Ok(out)
}

/// Saves the picture to the temp folder, for anyone who wants it.
pub fn save_snapshot(screen: usize, png: &[u8]) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("webwallpaper");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("screen-{}.png", screen + 1));
    std::fs::write(&path, png).ok()?;
    Some(path)
}

/// Makes `host` paint this picture until [`clear_snapshot`].
pub fn set_snapshot(host: HWND, png: &[u8]) -> Result<()> {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().context("bad snapshot")?;
    let mut buf = vec![0; reader.output_buffer_size().context("snapshot too large")?];
    let info = reader.next_frame(&mut buf).context("bad snapshot")?;
    let (w, h) = (info.width as i32, info.height as i32);
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        other => return Err(anyhow!("unexpected snapshot format {other:?}")),
    };
    if info.bit_depth != png::BitDepth::Eight {
        return Err(anyhow!("unexpected snapshot depth"));
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)? };
    let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize) };
    for (px, out) in buf[..info.buffer_size()]
        .chunks_exact(channels)
        .zip(dst.chunks_exact_mut(4))
    {
        out.copy_from_slice(&[px[2], px[1], px[0], 255]); // RGBA -> BGRA
    }

    store(host, bitmap, w, h);
    Ok(())
}

fn store(host: HWND, bitmap: HBITMAP, width: i32, height: i32) {
    clear_snapshot(host);
    SNAPSHOTS.with(|s| {
        s.borrow_mut().insert(
            host.0 as isize,
            Snapshot {
                bitmap,
                width,
                height,
            },
        )
    });
    unsafe {
        let _ = InvalidateRect(Some(host), None, false);
    }
}

/// Fallback when WebView2 sends no picture: asks Windows to draw the host
/// window, web view included, into a bitmap, and makes `host` paint that.
pub fn print_window(host: HWND) -> Result<()> {
    let mut rc = RECT::default();
    unsafe { GetClientRect(host, &mut rc)? };
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w <= 0 || h <= 0 {
        return Err(anyhow!("the window has no size"));
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let mem = CreateCompatibleDC(None);
        let old = SelectObject(mem, bitmap.into());
        let ok = PrintWindow(host, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        if !ok {
            let _ = DeleteObject(bitmap.into());
            return Err(anyhow!("PrintWindow failed"));
        }
        store(host, bitmap, w, h);
    }
    Ok(())
}

pub fn clear_snapshot(host: HWND) {
    if let Some(old) = SNAPSHOTS.with(|s| s.borrow_mut().remove(&(host.0 as isize))) {
        unsafe {
            let _ = DeleteObject(old.bitmap.into());
        }
    }
}

/// Paints the host's picture, if it has one. Returns false when there's none.
pub fn paint(host: HWND) -> bool {
    SNAPSHOTS.with(|s| {
        let snaps = s.borrow();
        let Some(snap) = snaps.get(&(host.0 as isize)) else {
            return false;
        };
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(host, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(host, &mut rc);
            let mem = CreateCompatibleDC(Some(hdc));
            let old = SelectObject(mem, snap.bitmap.into());
            SetStretchBltMode(hdc, HALFTONE);
            let _ = StretchBlt(
                hdc,
                0,
                0,
                rc.right - rc.left,
                rc.bottom - rc.top,
                Some(mem),
                0,
                0,
                snap.width,
                snap.height,
                SRCCOPY,
            );
            SelectObject(mem, old);
            let _ = DeleteDC(mem);
            let _ = EndPaint(host, &ps);
        }
        true
    })
}

/// Hides and suspends the web view (its host keeps painting the picture).
pub fn freeze(webview: &WebView) {
    let _ = webview.set_visible(false);
    if let Ok(wv3) = webview.webview().cast::<ICoreWebView2_3>() {
        let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
        unsafe {
            let _ = wv3.TrySuspend(&handler);
        }
    }
}

/// Wakes the web view and shows it again.
pub fn thaw(webview: &WebView) {
    if let Ok(wv3) = webview.webview().cast::<ICoreWebView2_3>() {
        unsafe {
            let _ = wv3.Resume();
        }
    }
    let _ = webview.set_visible(true);
}

/// Held by tests that open windows, since they look at the whole desktop.
#[cfg(test)]
pub static TEST_WINDOWS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn full_screen_windows_cover_their_monitor() {
        let left = r(0, 0, 1920, 1080);
        let right = r(1920, 0, 4480, 1440);
        assert!(covers(&r(0, 0, 1920, 1080), &left));
        assert!(covers(&r(-8, -8, 1928, 1088), &left)); // invisible borders
        assert!(covers(&r(1, 0, 1920, 1079), &left)); // a pixel short
        assert!(!covers(&r(-8, -8, 1928, 1048), &left)); // maximized, taskbar shows
        assert!(!covers(&r(0, 0, 1920, 1080), &right));
        assert!(covers(&r(1920, 0, 4480, 1440), &right));
    }

    /// Lists this test program's own file name, then opens, minimizes, hides
    /// and closes a small window.
    #[test]
    fn a_listed_app_counts_while_it_has_a_window() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, ShowWindow, SW_HIDE, SW_MINIMIZE, SW_SHOWNOACTIVATE,
            WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        let _alone = TEST_WINDOWS.lock();
        let me = exe_name(std::process::id()).unwrap();
        assert!(me.starts_with("webwallpaper"), "{me}");
        let list = vec!["eden.exe".to_string(), me.to_uppercase()];
        assert_eq!(open_app(&list), None);

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Pause test"),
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
        let show = |how| unsafe {
            let _ = ShowWindow(hwnd, how);
        };
        assert_eq!(open_app(&list), None, "not shown yet");
        show(SW_SHOWNOACTIVATE);
        assert_eq!(open_app(&list), Some(me.clone()), "in a small window");
        assert_eq!(open_app(&["eden.exe".to_string()]), None, "not listed");
        assert_eq!(open_app(&[]), None, "empty list");
        show(SW_MINIMIZE);
        assert_eq!(open_app(&list), Some(me.clone()), "minimized");
        show(SW_HIDE);
        assert_eq!(open_app(&list), None, "hidden, like in the tray");
        show(SW_SHOWNOACTIVATE);
        assert_eq!(open_app(&list), Some(me), "shown again");
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert_eq!(open_app(&list), None, "closed");
    }
}
