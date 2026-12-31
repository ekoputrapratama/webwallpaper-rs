//! Windows: one host window per monitor, each a child window placed between the
//! wallpaper and the desktop icons (see `desktop.rs`), with a WebView2 inside.
//! Plus the WebWallpaper window (theme store and settings), opened from the tray.

mod desktop;
mod idle;
mod pause;
mod running;

use std::cell::RefCell;
use std::collections::HashSet;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, GetStockObject, MapWindowPoints, BLACK_BRUSH, HBRUSH,
    HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_C_EVENT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowExW, GetMessageW, GetSystemMetrics, GetWindow, IsIconic, IsWindow, KillTimer,
    LoadIconW, MessageBoxW, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, ASFW_ANY, CW_USEDEFAULT, GW_HWNDPREV, HWND_MESSAGE,
    LWA_ALPHA, MA_NOACTIVATE, MB_ICONERROR, MB_OK, MINMAXINFO, MSG, SM_CXSCREEN, SM_CYSCREEN,
    SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE,
    SW_SHOW, SW_SHOWNA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_EX_STYLE, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_MOUSEACTIVATE, WM_PAINT, WM_QUIT, WM_TIMER,
    WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_OVERLAPPEDWINDOW,
};
use wry::raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use wry::{
    NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows,
    WebViewExtWindows,
};

use self::desktop::Layout;
use self::pause::Pause;
pub use self::running::running_apps;
use crate::app::App;
use crate::content::{self, PROTOCOL};
use crate::tray::{Action, Tray};
use crate::ui::{self, Effect, Ui, UI_PROTOCOL};

const CLASS_NAME: PCWSTR = w!("WebWallpaperHost");
/// The icon in windows/app.rc (MAKEINTRESOURCE(1)).
const APP_ICON: PCWSTR = PCWSTR(std::ptr::without_provenance(1));
const WINDOW_CLASS: PCWSTR = w!("WebWallpaperWindow");
/// Hidden window that receives wake-ups from worker threads and "open the
/// window" requests from a second copy of the program.
const MSG_CLASS: PCWSTR = w!("WebWallpaperMessages");
const WM_APP_WAKE: u32 = WM_APP + 1;
const WM_APP_OPEN: u32 = WM_APP + 2;
/// Full-screen check every second.
const PAUSE_EVERY_TICKS: u32 = 4;
/// How long to wait for WebView2's picture before falling back (2 seconds).
const CAPTURE_TIMEOUT_TICKS: u32 = 8;
/// A spare picture of each screen is taken 5 seconds after it loads, then every
/// 2 minutes, so a screen can pause at once without waiting for WebView2.
const WARM_FIRST_TICKS: u32 = 20;
const WARM_EVERY_TICKS: u32 = 480;
/// While a listed app is open you can still see the wallpaper, so a page that
/// just started loading gets 5 seconds to draw before it's paused.
const SETTLE_TICKS: u32 = 20;
const TICK_MS: u32 = 250;
/// Health checks (Explorer restarts, z-order, monitor changes) every 2 seconds.
const CHECK_EVERY_TICKS: u32 = 8;

/// Chromium otherwise decides the window is hidden behind the icons and stops drawing it.
const BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion \
     --disable-background-timer-throttling --disable-backgrounding-occluded-windows \
     --disable-renderer-backgrounding --autoplay-policy=no-user-gesture-required";

static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);
static MSG_HWND: AtomicIsize = AtomicIsize::new(0);

/// Things window procedures and web view callbacks hand to the main loop.
#[derive(Default)]
struct Pending {
    ipc: Vec<String>,
    open: bool,
    close: bool,
    wake: bool,
    /// Finished wallpaper pictures: (host window, PNG or None on failure).
    captures: Vec<(isize, Option<Vec<u8>>)>,
}

impl Pending {
    fn any(&self) -> bool {
        !self.ipc.is_empty() || self.open || self.close || self.wake || !self.captures.is_empty()
    }
}

thread_local! {
    /// Host windows that got WM_DESTROY (e.g. Explorer restarted and took them down).
    static DESTROYED: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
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
    pause: Pause,
    /// The latest picture of this screen's wallpaper (PNG).
    picture: Option<Vec<u8>>,
    /// Tick at which to take the next spare picture.
    warm_at: u32,
    /// A spare picture is on its way.
    warming: bool,
    /// What covered the screen at the last check, to log changes only.
    cover: Option<String>,
    /// Tick at which a newly loaded page has had time to draw.
    settled_at: u32,
}

impl Screen {
    fn new(hwnd: HWND, webview: WebView, now: u32) -> Self {
        Screen {
            hwnd,
            webview: Some(webview),
            pause: Pause::Live,
            picture: None,
            warm_at: now.wrapping_add(WARM_FIRST_TICKS),
            warming: false,
            cover: None,
            settled_at: now.wrapping_add(SETTLE_TICKS),
        }
    }

    /// The page changed: forget the old picture and take a new one soon.
    fn page_changed(&mut self, now: u32) {
        self.picture = None;
        self.warm_at = now.wrapping_add(WARM_FIRST_TICKS);
        self.settled_at = now.wrapping_add(SETTLE_TICKS);
        if self.pause != Pause::Live {
            if let Some(wv) = &self.webview {
                pause::thaw(wv);
            }
            pause::clear_snapshot(self.hwnd);
            self.pause = Pause::Live;
        }
    }
}

struct AppWindow {
    hwnd: HWND,
    webview: WebView,
}

struct State {
    app: App,
    ui: Ui,
    window: Option<AppWindow>,
    tray: Option<Tray>,
    context: WebContext,
    layout: Option<Layout>,
    screens: Vec<Screen>,
    monitor_rects: Vec<RECT>,
    ticks: u32,
    last_error: Option<String>,
    idle: idle::Idle,
    /// The PC was left alone long enough to pause the wallpaper.
    was_idle: bool,
    /// The listed app that was open at the last check, to log changes only.
    open_app: Option<String>,
}

/// `background`: started at sign-in, so if a copy is already running, leave it
/// alone instead of opening its window.
pub fn run(app: App, open_window: bool, background: bool) -> Result<()> {
    unsafe {
        // Only one copy at a time, or two wallpapers would stack up.
        // The handle is never closed, so the mutex lives as long as the process.
        let _mutex = CreateMutexW(None, true, w!("Local\\WebWallpaperRs.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if background {
                log::info!("already running; nothing to do for a sign-in start");
                return Ok(());
            }
            // Starting it again opens the running copy's window instead.
            if let Ok(other) = FindWindowExW(Some(HWND_MESSAGE), None, MSG_CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(other), WM_APP_OPEN, WPARAM(0), LPARAM(0));
                return Ok(());
            }
            return Err(anyhow!(
                "WebWallpaper is already running (look for its tray icon)"
            ));
        }

        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).context("OleInitialize failed")?;
        MAIN_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let _ = SetConsoleCtrlHandler(Some(on_console_ctrl), true);

        let hinstance = GetModuleHandleW(None)?;
        let app_icon = LoadIconW(Some(hinstance.into()), APP_ICON).unwrap_or_default();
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
        let window_class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hIcon: app_icon,
            hInstance: hinstance.into(),
            lpszClassName: WINDOW_CLASS,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        let msg_class = WNDCLASSW {
            lpfnWndProc: Some(msg_proc),
            hInstance: hinstance.into(),
            lpszClassName: MSG_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&window_class) == 0 || RegisterClassW(&msg_class) == 0 {
            return Err(anyhow!("RegisterClassW failed"));
        }
        let msg_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MSG_CLASS,
            w!("WebWallpaper"),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
        .context("couldn't create the message window")?;
        MSG_HWND.store(msg_hwnd.0 as isize, Ordering::SeqCst);
    }

    // Worker threads wake the main loop with a posted message (thread messages
    // would get lost while a dialog runs its own loop).
    let wake: ui::Waker = Arc::new(|| {
        let hwnd = HWND(MSG_HWND.load(Ordering::SeqCst) as _);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    });

    let data_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("webwallpaper")
        .join("WebView2");
    let mut state = State {
        ui: Ui::new(wake),
        window: None,
        tray: None,
        context: WebContext::new(Some(data_dir)),
        layout: None,
        screens: Vec::new(),
        monitor_rects: Vec::new(),
        ticks: 0,
        idle: idle::Idle::default(),
        was_idle: false,
        open_app: None,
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
    if open_window {
        state.open_window();
    }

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
        if PENDING.with(|p| p.borrow().any()) {
            state.pump();
        }
    }
    unsafe {
        let _ = KillTimer(None, timer);
    }
    state.close_window();
    state.detach(true);
    Ok(())
}

impl State {
    /// Finds the desktop layer and puts a web view on every monitor.
    fn attach(&mut self) -> Result<()> {
        let layout = desktop::find_layout(&self.app.config.windows_mode)?;
        log::info!("desktop layout: {}", layout.name());
        self.monitor_rects = monitors();
        self.app.set_monitors(
            self.monitor_rects
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    format!(
                        "Screen {} · {}×{}",
                        i + 1,
                        r.right - r.left,
                        r.bottom - r.top
                    )
                })
                .collect(),
        );
        for (i, rect) in self.monitor_rects.clone().into_iter().enumerate() {
            let hwnd = create_host(&layout, &rect)?;
            let url = self.app.screen_url(i);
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
            self.screens.push(Screen::new(hwnd, webview, self.ticks));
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
        if self.app.config.mute {
            set_muted(&webview, true);
        }
        if self.app.config.zoom != 1.0 {
            let _ = webview.zoom(self.app.config.zoom);
        }
        Ok(webview)
    }

    /// Opens the WebWallpaper window, or brings it to the front.
    fn open_window(&mut self) {
        if let Some(w) = &self.window {
            unsafe {
                if IsIconic(w.hwnd).as_bool() {
                    let _ = ShowWindow(w.hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(w.hwnd);
            }
            return;
        }
        match self.create_window() {
            Ok(w) => self.window = Some(w),
            Err(err) => {
                log::warn!("{err:#}");
                show_error(&format!("{err:#}"));
            }
        }
    }

    fn create_window(&mut self) -> Result<AppWindow> {
        let hwnd = unsafe {
            let scale = GetDpiForSystem().max(96) as f64 / 96.0;
            let (w, h) = ((1100.0 * scale) as i32, (760.0 * scale) as i32);
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let (x, y) = if sw > w && sh > h {
                ((sw - w) / 2, (sh - h) / 2)
            } else {
                (CW_USEDEFAULT, CW_USEDEFAULT)
            };
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                WINDOW_CLASS,
                w!("WebWallpaper"),
                WS_OVERLAPPEDWINDOW,
                x,
                y,
                w.min(sw.max(640)),
                h.min(sh.max(480)),
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )
            .context("couldn't create the WebWallpaper window")?;
            // Dark title bar to match the page (ignored before Windows 10 20H1).
            let dark = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const BOOL as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );
            hwnd
        };
        let origin = content::scheme_url(UI_PROTOCOL, "");
        let webview = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_url(ui::url())
            // Same arguments as the wallpaper views: WebView2 needs them to
            // match for every view sharing a data folder.
            .with_additional_browser_args(BROWSER_ARGS)
            .with_background_color((23, 23, 27, 255))
            .with_devtools(cfg!(debug_assertions))
            .with_custom_protocol(UI_PROTOCOL.into(), |_id, req| ui::handle_request(req))
            .with_ipc_handler(|req| PENDING.with(|p| p.borrow_mut().ipc.push(req.into_body())))
            // The page never leaves itself; links open in the browser through the app.
            .with_navigation_handler(move |url| url.starts_with(&origin))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .build(&Host(hwnd))
            .map_err(|e| {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                anyhow!("couldn't start WebView2 for the window ({e})")
            })?;
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        let _ = webview.focus();
        Ok(AppWindow { hwnd, webview })
    }

    fn close_window(&mut self) {
        if let Some(w) = self.window.take() {
            drop(w.webview);
            unsafe {
                let _ = DestroyWindow(w.hwnd);
            }
        }
    }

    /// Handles what window procedures and worker threads queued up.
    fn pump(&mut self) {
        let pending = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
        if pending.close {
            self.close_window();
        }
        if pending.open {
            self.open_window();
        }
        for (host, png) in pending.captures {
            self.finish_capture(host, png);
        }
        let mut effects = Vec::new();
        for body in &pending.ipc {
            effects.extend(self.ui.handle(&mut self.app, body));
        }
        effects.extend(self.ui.poll(&mut self.app));
        self.apply(effects);
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        let mut queue: std::collections::VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Load(target) => {
                    let now = self.ticks;
                    for (i, s) in self.screens.iter_mut().enumerate() {
                        if target.is_some_and(|t| t != i) {
                            continue;
                        }
                        s.page_changed(now);
                        if let Some(wv) = &s.webview {
                            if let Err(err) = wv.load_url(&self.app.screen_url(i)) {
                                log::warn!("load failed: {err}");
                            }
                        }
                    }
                }
                Effect::Reload => {
                    let now = self.ticks;
                    for s in &mut self.screens {
                        s.page_changed(now);
                    }
                    self.for_each_view(|wv| {
                        let _ = wv.reload();
                    });
                }
                Effect::Mute(m) => self.for_each_view(|wv| set_muted(wv, m)),
                Effect::Zoom(z) => self.for_each_view(|wv| {
                    let _ = wv.zoom(z);
                }),
                Effect::Rebuild => {
                    self.detach(false);
                    if let Err(err) = self.attach() {
                        let msg = format!("{err:#}");
                        log::warn!("{msg}");
                        self.last_error = Some(msg.clone());
                        self.detach(false);
                        queue.push_back(Effect::Send(serde_json::json!({
                            "type": "toast", "text": msg, "error": true
                        })));
                    }
                }
                Effect::Send(msg) => {
                    if let Some(w) = &self.window {
                        let _ = w.webview.evaluate_script(&ui::script_for(&msg));
                    }
                }
                Effect::TrayChanged => {
                    if let Some(tray) = &mut self.tray {
                        if let Err(err) = tray.refresh(&self.app) {
                            log::warn!("couldn't update the tray menu: {err:#}");
                        }
                    }
                }
                Effect::PickZip => {
                    let owner = self.window.as_ref().map(|w| w.hwnd);
                    let path = pick_zip(owner);
                    queue.extend(self.ui.zip_picked(&mut self.app, path));
                }
            }
        }
    }

    fn for_each_view(&self, mut f: impl FnMut(&WebView)) {
        for s in &self.screens {
            if let Some(wv) = &s.webview {
                f(wv);
            }
        }
    }

    /// Freezes every screen while a full-screen app covers any of them, while
    /// an app on the user's list is open, or while nobody is using the PC, and
    /// wakes them all after.
    fn check_pause(&mut self) {
        let covered = if self.app.config.pause_fullscreen {
            pause::covered_screens(&self.monitor_rects)
        } else {
            vec![None; self.screens.len()]
        };
        let idle = self.app.config.pause_idle && self.idle.is_idle();
        if idle != self.was_idle {
            log::info!(
                "{}",
                if idle {
                    "no input for a while: pausing so the screen can dim"
                } else {
                    "input again: the wallpaper can play"
                }
            );
            self.was_idle = idle;
        }
        let open_app = pause::open_app(&self.app.config.pause_apps);
        if open_app != self.open_app {
            match (&open_app, &self.open_app) {
                (Some(app), _) => log::info!("{app} is open: pausing"),
                (None, Some(app)) => log::info!("{app} is no longer open"),
                (None, None) => {}
            }
            self.open_app = open_app.clone();
        }
        let hidden = idle || covered.iter().any(Option::is_some);
        let now = self.ticks;
        for (i, screen) in self.screens.iter_mut().enumerate() {
            let cover = covered.get(i).cloned().flatten().map(|c| c.what);
            if cover != screen.cover {
                match &cover {
                    Some(what) => log::info!("screen {} is covered by {what}", i + 1),
                    None => log::info!("screen {} is no longer covered", i + 1),
                }
                screen.cover = cover.clone();
            }
            let Some(wv) = &screen.webview else { continue };
            let settled = reached(now, screen.settled_at);
            let pause = hidden || (open_app.is_some() && (settled || screen.pause != Pause::Live));
            match (screen.pause, pause) {
                (Pause::Live, true) => {
                    // A hidden screen can use its spare picture at once. A
                    // screen you can still see gets a fresh one, so it doesn't
                    // jump back to an older frame.
                    let spare = if cover.is_some() {
                        screen.picture.clone()
                    } else {
                        None
                    };
                    if let Some(png) = spare {
                        match show_picture(i, screen.hwnd, &png) {
                            Ok(()) => {
                                log::info!("screen {}: paused on its latest picture", i + 1);
                                pause::freeze(wv);
                                screen.pause = Pause::Paused;
                                continue;
                            }
                            Err(err) => log::warn!(
                                "screen {}: couldn't show its latest picture: {err:#}",
                                i + 1
                            ),
                        }
                    }
                    let host = screen.hwnd.0 as isize;
                    match pause::capture(wv, move |png| {
                        PENDING.with(|p| p.borrow_mut().captures.push((host, png)));
                    }) {
                        Ok(()) => {
                            log::info!("screen {}: taking a picture before pausing", i + 1);
                            screen.pause = Pause::Capturing(now);
                        }
                        Err(err) => {
                            log::warn!("screen {}: couldn't take a picture: {err:#}", i + 1);
                            pause_without_capture(i, screen.hwnd, wv);
                            screen.pause = Pause::Paused;
                        }
                    }
                }
                (Pause::Capturing(since), true)
                    if now.wrapping_sub(since) >= CAPTURE_TIMEOUT_TICKS =>
                {
                    log::warn!(
                        "screen {}: WebView2 sent no picture within 2 seconds",
                        i + 1
                    );
                    pause_without_capture(i, screen.hwnd, wv);
                    screen.pause = Pause::Paused;
                }
                (Pause::Paused, false) => {
                    log::info!("screen {}: resuming", i + 1);
                    pause::thaw(wv);
                    pause::clear_snapshot(screen.hwnd);
                    screen.pause = Pause::Live;
                }
                (Pause::Capturing(_), false) => screen.pause = Pause::Live,
                (Pause::Live, false) if !screen.warming && reached(now, screen.warm_at) => {
                    // Time for a spare picture.
                    let host = screen.hwnd.0 as isize;
                    screen.warm_at = now.wrapping_add(WARM_EVERY_TICKS);
                    match pause::capture(wv, move |png| {
                        PENDING.with(|p| p.borrow_mut().captures.push((host, png)));
                    }) {
                        Ok(()) => screen.warming = true,
                        Err(err) => {
                            log::warn!("screen {}: couldn't take a picture: {err:#}", i + 1)
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A picture came back: keep it, and if the screen is waiting to pause, pause it.
    fn finish_capture(&mut self, host: isize, png: Option<Vec<u8>>) {
        let Some((i, screen)) = self
            .screens
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.hwnd.0 as isize == host)
        else {
            return; // the wallpaper was rebuilt meanwhile
        };
        screen.warming = false;
        match &png {
            Some(png) => {
                log::debug!("screen {}: got a picture ({} bytes)", i + 1, png.len());
                screen.picture = Some(png.clone());
            }
            None => log::warn!("screen {}: WebView2 couldn't take a picture", i + 1),
        }
        if !matches!(screen.pause, Pause::Capturing(_)) {
            return; // a spare picture, or uncovered before it arrived
        }
        let Some(wv) = &screen.webview else { return };
        let shown = match &png {
            Some(png) => show_picture(i, screen.hwnd, png),
            None => Err(anyhow!("no picture")),
        };
        match shown {
            Ok(()) => {
                log::info!("screen {}: paused", i + 1);
                pause::freeze(wv);
            }
            Err(err) => {
                log::warn!("screen {}: couldn't show the picture: {err:#}", i + 1);
                pause_without_capture(i, screen.hwnd, wv);
            }
        }
        screen.pause = Pause::Paused;
    }

    /// Removes our windows. On quit in the classic layout, asks Windows to repaint
    /// the normal wallpaper, since the WorkerW otherwise keeps our last frame.
    fn detach(&mut self, quitting: bool) {
        for screen in self.screens.drain(..) {
            drop(screen.webview);
            pause::clear_snapshot(screen.hwnd);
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
        let actions = self.tray.as_ref().map(Tray::poll).unwrap_or_default();
        for action in actions {
            match action {
                Action::OpenWindow => self.open_window(),
                Action::ShowTheme(id) => {
                    self.app.switch_theme(None, id.as_deref());
                    if let Some(tray) = &self.tray {
                        tray.mark_current(&self.app);
                    }
                    let state = self.ui.state(&self.app);
                    self.apply(vec![Effect::Load(None), state]);
                }
                Action::Reload => self.apply(vec![Effect::Reload]),
                Action::OpenFolder => self.app.open_themes_folder(),
                Action::Quit => return true,
            }
        }
        self.pump();

        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % PAUSE_EVERY_TICKS == 0 && !self.screens.is_empty() {
            self.check_pause();
        }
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
        // A paused screen paints the still picture of its wallpaper.
        WM_PAINT if pause::paint(hwnd) => LRESULT(0),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            DESTROYED.with(|d| d.borrow_mut().insert(hwnd.0 as isize));
            pause::clear_snapshot(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            // The main loop drops the web view first, then destroys the window.
            PENDING.with(|p| p.borrow_mut().close = true);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let scale = GetDpiForSystem().max(96) as i32;
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT {
                x: 640 * scale / 96,
                y: 480 * scale / 96,
            };
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn msg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_WAKE => {
            PENDING.with(|p| p.borrow_mut().wake = true);
            LRESULT(0)
        }
        WM_APP_OPEN => {
            PENDING.with(|p| p.borrow_mut().open = true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn set_muted(webview: &WebView, muted: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
    use windows::core::Interface;
    match webview.webview().cast::<ICoreWebView2_8>() {
        Ok(wv) => unsafe {
            if let Err(err) = wv.SetIsMuted(muted) {
                log::warn!("couldn't change mute: {err}");
            }
        },
        Err(_) => log::warn!("this WebView2 version can't mute; update the WebView2 Runtime"),
    }
}

/// Asks for a theme .zip with the standard Open dialog.
fn pick_zip(owner: Option<HWND>) -> Option<PathBuf> {
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> = "Theme files (*.zip)\0*.zip\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("Install a WebWallpaper theme"),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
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

/// Whether tick `at` has come, also after the counter wraps around.
fn reached(now: u32, at: u32) -> bool {
    now.wrapping_sub(at) < u32::MAX / 2
}

/// Saves a screen's picture to the temp folder and makes its host paint it.
fn show_picture(i: usize, host: HWND, png: &[u8]) -> Result<()> {
    if let Some(path) = pause::save_snapshot(i, png) {
        log::debug!("saved screen {} picture to {}", i + 1, path.display());
    }
    pause::set_snapshot(host, png)
}

/// Pauses a screen when WebView2 gave no picture: Windows draws the window
/// into a bitmap instead. The screen pauses either way, since it's hidden.
fn pause_without_capture(i: usize, host: HWND, wv: &WebView) {
    match pause::print_window(host) {
        Ok(()) => log::info!("screen {}: paused on a picture from Windows", i + 1),
        Err(err) => log::warn!("screen {}: paused without a picture ({err:#})", i + 1),
    }
    pause::freeze(wv);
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
