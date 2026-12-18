//! Windows: one host window per monitor, each a child window placed between the
//! wallpaper and the desktop icons (see `desktop.rs`), with a WebView2 inside.

mod desktop;

use std::cell::RefCell;
use std::collections::HashSet;
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{anyhow, Context, Result};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, GetStockObject, MapWindowPoints, BLACK_BRUSH, HBRUSH,
    HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_C_EVENT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindow,
    IsWindow, KillTimer, MessageBoxW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, GW_HWNDPREV, LWA_ALPHA, MA_NOACTIVATE, MB_ICONERROR, MB_OK, MSG,
    SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_QUIT,
    WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE,
};
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

use self::desktop::Layout;
use crate::app::App;
use crate::content::PROTOCOL;
use crate::tray::{Action, Tray};

const CLASS_NAME: PCWSTR = w!("WebWallpaperHost");
const TICK_MS: u32 = 250;
/// Health checks (Explorer restarts, z-order, monitor changes) every 2 seconds.
const CHECK_EVERY_TICKS: u32 = 8;

/// Chromium otherwise decides the window is hidden behind the icons and stops drawing it.
const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion \
     --disable-background-timer-throttling --disable-backgrounding-occluded-windows \
     --disable-renderer-backgrounding --autoplay-policy=no-user-gesture-required";

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// Host windows that got WM_DESTROY (e.g. Explorer restarted and took them down).
    static DESTROYED: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

pub fn show_error(msg: &str) {
    let text: Vec<u16> = format!("{msg}\0").encode_utf16().collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("WebWallpaper"),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub fn diagnose() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let report = desktop::diagnose_report();
    println!("{report}");
    for (i, m) in monitors().iter().enumerate() {
        println!(
            "monitor {i}: {}x{} at {},{}",
            m.right - m.left,
            m.bottom - m.top,
            m.left,
            m.top
        );
    }
}

/// Wraps an HWND so wry can build a web view inside it.
struct Host(HWND);

impl HasWindowHandle for Host {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0 .0 as isize).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
        // SAFETY: the HWND outlives the borrow; we only destroy it after the web view is dropped.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

struct Screen {
    hwnd: HWND,
    webview: Option<WebView>,
}

struct State {
    app: App,
    tray: Option<Tray>,
    context: WebContext,
    layout: Option<Layout>,
    screens: Vec<Screen>,
    monitor_rects: Vec<RECT>,
    ticks: u32,
    last_error: Option<String>,
}

pub fn run(app: App) -> Result<()> {
    unsafe {
        // Only one copy at a time, or two wallpapers would stack up.
        // The handle is never closed, so the mutex lives as long as the process.
        let _mutex = CreateMutexW(None, true, w!("Local\\WebWallpaperRs.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Err(anyhow!(
                "WebWallpaper is already running (look for its tray icon)"
            ));
        }

        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).context("OleInitialize failed")?;
        MAIN_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let _ = SetConsoleCtrlHandler(Some(on_console_ctrl), true);

        let hinstance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(anyhow!("RegisterClassW failed"));
        }
    }

    let data_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("webwallpaper")
        .join("WebView2");
    let mut state = State {
        tray: None,
        context: WebContext::new(Some(data_dir)),
        layout: None,
        screens: Vec::new(),
        monitor_rects: Vec::new(),
        ticks: 0,
        last_error: None,
        app,
    };

    // The first attach must work, so problems show up right away.
    state.attach()?;
    state.tray = match Tray::new(&state.app) {
        Ok(t) => Some(t),
        Err(err) => {
            log::warn!("no tray icon: {err:#}");
            None
        }
    };

    let timer = unsafe { SetTimer(None, 0, TICK_MS, None) };
    let mut msg = MSG::default();
    loop {
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            break; // WM_QUIT or error
        }
        if msg.message == WM_TIMER && msg.hwnd.is_invalid() && msg.wParam.0 == timer {
            if state.tick() {
                unsafe { PostQuitMessage(0) };
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        let _ = KillTimer(None, timer);
    }
    state.detach(true);
    Ok(())
}

impl State {
    /// Finds the desktop layer and puts a web view on every monitor.
    fn attach(&mut self) -> Result<()> {
        let layout = desktop::find_layout(&self.app.config.windows_mode)?;
        log::info!("desktop layout: {}", layout.name());
        self.monitor_rects = monitors();
        let url = self.app.content.start_url();
        for (i, rect) in self.monitor_rects.clone().into_iter().enumerate() {
            let hwnd = create_host(&layout, &rect)?;
            let webview = self.build_webview(hwnd, &url).inspect_err(|_| unsafe {
                let _ = DestroyWindow(hwnd);
            })?;
            log::info!(
                "monitor {i}: {}x{} at {},{}",
                rect.right - rect.left,
                rect.bottom - rect.top,
                rect.left,
                rect.top
            );
            self.screens.push(Screen {
                hwnd,
                webview: Some(webview),
            });
        }
        self.layout = Some(layout);
        self.last_error = None;
        Ok(())
    }

    fn build_webview(&mut self, hwnd: HWND, url: &str) -> Result<WebView> {
        let server = self.app.server.clone();
        let webview = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_url(url)
            .with_autoplay(self.app.config.autoplay)
            .with_additional_browser_args(BROWSER_ARGS)
            .with_default_context_menus(false)
            .with_custom_protocol(PROTOCOL.into(), move |_id, req| server.handle(req))
            .build(&Host(hwnd))
            .map_err(|e| {
                anyhow!(
                    "couldn't start WebView2 ({e}). If this persists, install the \
                     Microsoft Edge WebView2 Runtime from microsoft.com"
                )
            })?;
        Ok(webview)
    }

    /// Removes our windows. On quit in the classic layout, asks Windows to repaint
    /// the normal wallpaper, since the WorkerW otherwise keeps our last frame.
    fn detach(&mut self, quitting: bool) {
        for screen in self.screens.drain(..) {
            drop(screen.webview);
            unsafe {
                if IsWindow(Some(screen.hwnd)).as_bool() {
                    let _ = DestroyWindow(screen.hwnd);
                }
            }
        }
        if quitting && matches!(self.layout, Some(Layout::Classic { .. })) {
            refresh_wallpaper();
        }
        self.layout = None;
    }

    /// Runs every 250 ms. Returns true when the app should quit.
    fn tick(&mut self) -> bool {
        if let Some(tray) = &self.tray {
            for action in tray.poll() {
                match action {
                    Action::ShowTheme(id) => {
                        let url = self.app.switch_theme(id.as_deref());
                        tray.mark_current(self.app.current_theme_id());
                        for s in &self.screens {
                            if let Some(wv) = &s.webview {
                                if let Err(err) = wv.load_url(&url) {
                                    log::warn!("load failed: {err}");
                                }
                            }
                        }
                    }
                    Action::Reload => {
                        for s in &self.screens {
                            if let Some(wv) = &s.webview {
                                let _ = wv.reload();
                            }
                        }
                    }
                    Action::OpenFolder => self.app.open_themes_folder(),
                    Action::Quit => return true,
                }
            }
        }

        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % CHECK_EVERY_TICKS == 0 {
            self.check_health();
        }
        false
    }

    /// Rebuilds after Explorer restarts or monitors change, and keeps us under the icons.
    fn check_health(&mut self) {
        let lost = self.layout.is_none_or(|l| !l.is_alive())
            || self.screens.iter().any(|s| {
                DESTROYED.with(|d| d.borrow().contains(&(s.hwnd.0 as isize)))
                    || unsafe { !IsWindow(Some(s.hwnd)).as_bool() }
            });
        let monitors_changed = monitors() != self.monitor_rects;

        if lost || monitors_changed {
            log::info!(
                "{}; rebuilding the wallpaper",
                if lost {
                    "desktop window changed (Explorer restarted?)"
                } else {
                    "monitors changed"
                }
            );
            self.detach(false);
            DESTROYED.with(|d| d.borrow_mut().clear());
            if let Err(err) = self.attach() {
                // Explorer may still be starting; try again on the next check.
                let msg = format!("{err:#}");
                if self.last_error.as_deref() != Some(msg.as_str()) {
                    log::warn!("{msg}");
                    self.last_error = Some(msg);
                }
                self.detach(false);
            }
            return;
        }

        // Explorer sometimes recreates its WorkerW above ours; put ourselves back under the icons.
        if let Some(Layout::Raised { defview, .. }) = self.layout {
            for s in &self.screens {
                let above = unsafe { GetWindow(s.hwnd, GW_HWNDPREV).ok() };
                if above != Some(defview) {
                    log::debug!("restoring z-order below the icons");
                    place_below_icons(s.hwnd, defview);
                }
            }
        }
    }
}

fn place_below_icons(hwnd: HWND, defview: HWND) {
    unsafe {
        // Inserting "after" the icon view puts us directly beneath it.
        let _ = SetWindowPos(
            hwnd,
            Some(defview),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Creates the child window that will hold the web view for one monitor.
fn create_host(layout: &Layout, monitor: &RECT) -> Result<HWND> {
    let parent = layout.parent();
    // Monitor rects are in screen coordinates; the child needs its parent's.
    let mut pts = [
        POINT {
            x: monitor.left,
            y: monitor.top,
        },
        POINT {
            x: monitor.right,
            y: monitor.bottom,
        },
    ];
    unsafe {
        MapWindowPoints(None, Some(parent), &mut pts);
    }
    let (x, y) = (pts[0].x, pts[0].y);
    let (w, h) = (pts[1].x - pts[0].x, pts[1].y - pts[0].y);

    let raised = matches!(layout, Layout::Raised { .. });
    let mut ex = WS_EX_NOACTIVATE;
    if raised {
        ex |= WS_EX_LAYERED;
    }
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            ex,
            CLASS_NAME,
            w!("WebWallpaper"),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(hinstance.into()),
            None,
        )
        .context("couldn't create the wallpaper window")?;

        if raised {
            // Must happen before the window is shown, or DWM never draws it.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
                .context("SetLayeredWindowAttributes failed")?;
            if let Layout::Raised { defview, .. } = layout {
                place_below_icons(hwnd, *defview);
            }
        }
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        Ok(hwnd)
    }
}

unsafe extern "system" fn host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Painted black by the class brush; skip default erase to avoid a white flash.
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            DESTROYED.with(|d| d.borrow_mut().insert(hwnd.0 as isize));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn on_console_ctrl(ctrl: u32) -> BOOL {
    if ctrl == CTRL_C_EVENT || ctrl <= 2 {
        // Let the main thread clean up so the normal wallpaper comes back.
        let _ = PostThreadMessageW(
            MAIN_THREAD.load(Ordering::SeqCst),
            WM_QUIT,
            WPARAM(0),
            LPARAM(0),
        );
        return BOOL(1);
    }
    BOOL(0)
}

fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn visit(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            (*(out.0 as *mut Vec<RECT>)).push(info.rcMonitor);
        }
        BOOL(1)
    }
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(visit), LPARAM(&mut out as *mut _ as isize));
    }
    out.sort_by_key(|r| (r.left, r.top));
    out
}

/// Re-applies the current wallpaper so Windows repaints it over our last frame.
fn refresh_wallpaper() {
    let mut buf = [0u16; 1024];
    unsafe {
        if SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            let _ = SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(buf.as_mut_ptr().cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }
}
