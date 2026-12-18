#[cfg(windows)]
mod win32;
#[cfg(windows)]
pub use self::win32::{diagnose, run, show_error};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use self::linux::{diagnose, run, show_error};
