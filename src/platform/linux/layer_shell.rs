//! Minimal runtime binding to the gtk-layer-shell C library.
//!
//! It's loaded with `dlopen` so the app still starts on X11 machines that don't
//! have the library installed. Only the handful of calls we need are bound.

use std::ffi::{c_char, c_int, CString};

use gtk::glib::translate::ToGlibPtr;
use libloading::{Library, Symbol};

type GtkWindowPtr = *mut gtk::ffi::GtkWindow;
type GdkMonitorPtr = *mut gtk::gdk::ffi::GdkMonitor;

const LAYER_BACKGROUND: c_int = 0;
const EDGES: [c_int; 4] = [0, 1, 2, 3]; // left, right, top, bottom
const KEYBOARD_MODE_NONE: c_int = 0;

pub struct LayerShell {
    lib: Library,
}

impl LayerShell {
    pub fn load() -> Option<Self> {
        for name in ["libgtk-layer-shell.so.0", "libgtk-layer-shell.so"] {
            // SAFETY: loading a well-known shared library with no init side effects.
            if let Ok(lib) = unsafe { Library::new(name) } {
                return Some(Self { lib });
            }
        }
        None
    }

    pub fn is_supported(&self) -> bool {
        // gtk_layer_is_supported() appeared in 0.6; older versions just assume support.
        unsafe {
            match self
                .lib
                .get::<unsafe extern "C" fn() -> c_int>(b"gtk_layer_is_supported\0")
            {
                Ok(f) => f() != 0,
                Err(_) => true,
            }
        }
    }

    /// Turns `window` into a full-screen background surface on `monitor`.
    /// Must be called before the window is shown.
    pub fn make_background(
        &self,
        window: &gtk::Window,
        monitor: &gtk::gdk::Monitor,
    ) -> anyhow::Result<()> {
        let w: GtkWindowPtr = window.to_glib_none().0;
        let m: GdkMonitorPtr = monitor.to_glib_none().0;
        let namespace = CString::new("webwallpaper").unwrap();
        unsafe {
            let init: Symbol<unsafe extern "C" fn(GtkWindowPtr)> =
                self.lib.get(b"gtk_layer_init_for_window\0")?;
            let set_layer: Symbol<unsafe extern "C" fn(GtkWindowPtr, c_int)> =
                self.lib.get(b"gtk_layer_set_layer\0")?;
            let set_anchor: Symbol<unsafe extern "C" fn(GtkWindowPtr, c_int, c_int)> =
                self.lib.get(b"gtk_layer_set_anchor\0")?;
            let set_zone: Symbol<unsafe extern "C" fn(GtkWindowPtr, c_int)> =
                self.lib.get(b"gtk_layer_set_exclusive_zone\0")?;
            let set_monitor: Symbol<unsafe extern "C" fn(GtkWindowPtr, GdkMonitorPtr)> =
                self.lib.get(b"gtk_layer_set_monitor\0")?;
            let set_ns: Symbol<unsafe extern "C" fn(GtkWindowPtr, *const c_char)> =
                self.lib.get(b"gtk_layer_set_namespace\0")?;

            init(w);
            set_layer(w, LAYER_BACKGROUND);
            for edge in EDGES {
                set_anchor(w, edge, 1);
            }
            // -1: don't move for panels, cover the whole output.
            set_zone(w, -1);
            set_monitor(w, m);
            set_ns(w, namespace.as_ptr());
            if let Ok(set_kb) = self
                .lib
                .get::<unsafe extern "C" fn(GtkWindowPtr, c_int)>(b"gtk_layer_set_keyboard_mode\0")
            {
                set_kb(w, KEYBOARD_MODE_NONE);
            }
        }
        Ok(())
    }
}
