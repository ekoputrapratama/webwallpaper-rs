//! Pausing a screen's wallpaper while a full-screen app covers it.
//!
//! A paused screen shows a still picture of its wallpaper (taken with WebView2's
//! CapturePreview, also saved to the temp folder) painted by our host window,
//! while the web view is hidden and suspended so it uses no CPU or GPU. The
//! user's Windows wallpaper setting is never touched.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_3, COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
};
use webview2_com::{CapturePreviewCompletedHandler, TrySuspendCompletedHandler};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    SHCreateMemStream, SHQueryUserNotificationState, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetClientRect, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible,
};
use wry::{WebView, WebViewExtWindows};

/// Where one screen's wallpaper stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    Live,
    /// Waiting for the picture before hiding the web view.
    Capturing,
    Paused,
    /// The picture couldn't be taken; stays live until the screen is uncovered.
    Failed,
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

/// Which screens the foreground app fills completely, in `monitors` order.
pub fn covered_screens(monitors: &[RECT]) -> Vec<bool> {
    let none = vec![false; monitors.len()];
    // Exclusive full-screen games and presentations: pause everything.
    if let Ok(state) = unsafe { SHQueryUserNotificationState() } {
        if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
            return vec![true; monitors.len()];
        }
    }
    let Some(rect) = foreground_app_rect() else {
        return none;
    };
    monitors
        .iter()
        .map(|m| {
            rect.left <= m.left
                && rect.top <= m.top
                && rect.right >= m.right
                && rect.bottom >= m.bottom
        })
        .collect()
}

/// The window rectangle of the foreground app, if it's a normal app window.
fn foreground_app_rect() -> Option<RECT> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None; // our own window
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(fg, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..len]);
        // The desktop and the taskbar cover the screen but aren't apps.
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            fg,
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
        GetWindowRect(fg, &mut rect).ok()?;
        Some(rect)
    }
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

    clear_snapshot(host);
    SNAPSHOTS.with(|s| {
        s.borrow_mut().insert(
            host.0 as isize,
            Snapshot {
                bitmap,
                width: w,
                height: h,
            },
        )
    });
    unsafe {
        let _ = InvalidateRect(Some(host), None, false);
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
