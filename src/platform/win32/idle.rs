//! Lets the screen dim and turn off while the wallpaper runs.
//!
//! WebView2 keeps the display awake while a video plays in a page it thinks
//! you can see, and the wallpaper is always "visible". So when nobody has
//! touched the mouse or keyboard for a while, the wallpaper pauses like it
//! does for a full-screen app, which hands the screen timeout back to Windows.

use windows::Win32::Foundation::{HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::SystemServices::{
    GUID_VIDEO_DIM_TIMEOUT, GUID_VIDEO_POWERDOWN_TIMEOUT, GUID_VIDEO_SUBGROUP,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::core::GUID;

/// Never wait longer than this before pausing. The screen timeout counts
/// again from the pause, so a short wait keeps it close to what you set.
const MAX_WAIT_SECS: u32 = 60;
/// Windows' power settings are read again this often.
const REREAD_SECS: u32 = 60;

#[derive(Default)]
pub struct Idle {
    /// Seconds without input before the wallpaper pauses; `None` when the
    /// screen is set to never dim or turn off, so there's nothing to give back.
    wait: Option<u32>,
    read_at: Option<u32>,
}

impl Idle {
    /// Whether the PC has been left alone long enough to pause.
    pub fn is_idle(&mut self) -> bool {
        let now = unsafe { GetTickCount() };
        if self
            .read_at
            .is_none_or(|at| now.wrapping_sub(at) >= REREAD_SECS * 1000)
        {
            let timeout = screen_timeout();
            let wait = timeout.map(wait_for);
            if wait != self.wait {
                match (timeout, wait) {
                    (Some(t), Some(w)) => log::info!(
                        "the screen dims or turns off after {t} s idle; the wallpaper pauses after {w} s idle"
                    ),
                    _ => log::info!("the screen never turns off, so the wallpaper won't pause when idle"),
                }
            }
            self.wait = wait;
            self.read_at = Some(now);
        }
        match (self.wait, idle_ms(now)) {
            (Some(wait), Some(ms)) => ms >= wait * 1000,
            _ => false,
        }
    }
}

/// How long to wait before pausing, for a screen timeout of `timeout` seconds.
fn wait_for(timeout: u32) -> u32 {
    (timeout / 2).clamp(5, MAX_WAIT_SECS)
}

/// Milliseconds since the last mouse or keyboard input.
fn idle_ms(now: u32) -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then(|| now.wrapping_sub(info.dwTime))
}

/// The shorter of the screen's dim and turn-off timeouts in the current power
/// plan, for the current power source. `None` when both are "never".
fn screen_timeout() -> Option<u32> {
    let on_battery = {
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 0
    };
    unsafe {
        let mut scheme: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut scheme) != WIN32_ERROR(0) || scheme.is_null() {
            return None;
        }
        let read = |setting: &GUID| -> Option<u32> {
            let mut value = 0u32;
            let err = if on_battery {
                WIN32_ERROR(PowerReadDCValueIndex(
                    None,
                    Some(scheme),
                    Some(&GUID_VIDEO_SUBGROUP),
                    Some(setting),
                    &mut value,
                ))
            } else {
                PowerReadACValueIndex(
                    None,
                    Some(scheme),
                    Some(&GUID_VIDEO_SUBGROUP),
                    Some(setting),
                    &mut value,
                )
            };
            (err == WIN32_ERROR(0) && value > 0).then_some(value)
        };
        let timeout = [
            read(&GUID_VIDEO_DIM_TIMEOUT),
            read(&GUID_VIDEO_POWERDOWN_TIMEOUT),
        ]
        .into_iter()
        .flatten()
        .min();
        LocalFree(Some(HLOCAL(scheme.cast())));
        timeout
    }
}

#[cfg(test)]
mod tests {
    use super::wait_for;

    #[test]
    fn waits_half_the_timeout_up_to_a_minute() {
        assert_eq!(wait_for(30), 15);
        assert_eq!(wait_for(5), 5);
        assert_eq!(wait_for(600), 60);
    }
}
