//! Starting WebWallpaper when the user signs in.
//!
//! - Windows: a value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`,
//!   or, when installed from an MSIX package (Microsoft Store), the package's
//!   startup task, since a packaged app's Run key isn't seen by Windows.
//! - Linux: `~/.config/autostart/webwallpaper.desktop` (XDG autostart).
//!
//! A start at sign-in runs with `--background` (or, from the package, as its
//! startup task), so it shows only the wallpaper and never opens the window.

use anyhow::Result;

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, Result};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE: PCWSTR = w!("WebWallpaper");

    pub fn is_enabled() -> bool {
        if packaged::is_packaged() {
            return packaged::is_enabled();
        }
        let mut size = 0u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                KEY,
                VALUE,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
            .is_ok()
        }
    }

    pub fn set(enabled: bool) -> Result<()> {
        if packaged::is_packaged() {
            return packaged::set(enabled);
        }
        if enabled {
            let exe = std::env::current_exe()?;
            let cmd = format!("\"{}\" --background", exe.display());
            let data: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    KEY,
                    VALUE,
                    REG_SZ.0,
                    Some(data.as_ptr().cast()),
                    (data.len() * 2) as u32,
                )
                .ok()
                .map_err(|e| anyhow!("couldn't add WebWallpaper to sign-in apps: {e}"))
            }
        } else {
            let err = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, VALUE) };
            if err.is_ok() || err == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(anyhow!(
                    "couldn't remove WebWallpaper from sign-in apps: {err:?}"
                ))
            }
        }
    }

    /// The Run entry's command line, if there is one.
    fn run_command() -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                KEY,
                VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .is_ok()
        };
        let len = (size as usize / 2).saturating_sub(1);
        ok.then(|| String::from_utf16_lossy(&buf[..len.min(buf.len())]))
    }

    pub fn refresh() {
        if packaged::is_packaged() {
            return;
        }
        if run_command().is_some_and(|cmd| !cmd.contains("--background")) {
            if let Err(err) = set(true) {
                log::warn!("couldn't update the sign-in entry: {err:#}");
            }
        }
    }

    pub fn launched_at_sign_in() -> bool {
        packaged::is_packaged() && packaged::launched_by_startup_task()
    }

    /// The startup task declared in windows/msix/AppxManifest.xml.
    mod packaged {
        use anyhow::{anyhow, Result};
        use windows::core::HSTRING;
        use windows::ApplicationModel::{StartupTask, StartupTaskState};
        use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
        use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

        const TASK_ID: &str = "WebWallpaperStartup";

        /// True when running from an installed MSIX package.
        pub fn is_packaged() -> bool {
            let mut len = 0u32;
            unsafe { GetCurrentPackageFullName(&mut len, None) != APPMODEL_ERROR_NO_PACKAGE }
        }

        /// Runs `f` on a short-lived thread of its own, so waiting for the
        /// Windows Runtime never blocks inside the UI thread's apartment.
        fn on_worker<T: Send + 'static>(
            f: impl FnOnce() -> windows::core::Result<T> + Send + 'static,
        ) -> Result<T> {
            std::thread::spawn(move || {
                let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let out = f();
                if init.is_ok() {
                    unsafe { CoUninitialize() };
                }
                out
            })
            .join()
            .map_err(|_| anyhow!("the startup task check crashed"))?
            .map_err(|e| anyhow!("{e}"))
        }

        fn task() -> windows::core::Result<StartupTask> {
            StartupTask::GetAsync(&HSTRING::from(TASK_ID))?.join()
        }

        /// True when Windows started this copy for the package's startup task.
        pub fn launched_by_startup_task() -> bool {
            use windows::ApplicationModel::Activation::ActivationKind;
            use windows::ApplicationModel::AppInstance;
            on_worker(|| AppInstance::GetActivatedEventArgs()?.Kind())
                .is_ok_and(|kind| kind == ActivationKind::StartupTask)
        }

        pub fn is_enabled() -> bool {
            on_worker(|| task()?.State()).is_ok_and(|s| {
                s == StartupTaskState::Enabled || s == StartupTaskState::EnabledByPolicy
            })
        }

        pub fn set(enabled: bool) -> Result<()> {
            if !enabled {
                return on_worker(|| task()?.Disable());
            }
            let state = on_worker(|| task()?.RequestEnableAsync()?.join())?;
            match state {
                StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => Ok(()),
                StartupTaskState::DisabledByUser => Err(anyhow!(
                    "WebWallpaper is turned off under Startup apps in Windows Settings; \
                     turn it on there"
                )),
                StartupTaskState::DisabledByPolicy => Err(anyhow!(
                    "your organization doesn't allow apps to start when you sign in"
                )),
                _ => Err(anyhow!("Windows didn't turn on starting at sign-in")),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::fs;
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    fn entry_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("autostart").join("webwallpaper.desktop"))
    }

    pub fn desktop_entry(exe: &str) -> String {
        // Exec needs quoting when the path has spaces; backslashes and quotes escaped.
        let quoted = format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""));
        format!(
            "[Desktop Entry]\nType=Application\nName=WebWallpaper\n\
             Comment=Live web wallpaper\nExec={quoted} --background\nTerminal=false\n\
             X-GNOME-Autostart-enabled=true\n"
        )
    }

    pub fn is_enabled() -> bool {
        entry_path().is_some_and(|p| p.is_file())
    }

    pub fn refresh() {
        let Some(path) = entry_path() else { return };
        if fs::read_to_string(&path).is_ok_and(|e| !e.contains("--background")) {
            if let Err(err) = set(true) {
                log::warn!("couldn't update the sign-in entry: {err:#}");
            }
        }
    }

    pub fn launched_at_sign_in() -> bool {
        false
    }

    pub fn set(enabled: bool) -> Result<()> {
        let path = entry_path().context("no config folder")?;
        if enabled {
            let exe = std::env::current_exe()?;
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, desktop_entry(&exe.to_string_lossy()))
                .with_context(|| format!("couldn't write {}", path.display()))?;
        } else if path.exists() {
            fs::remove_file(&path)
                .with_context(|| format!("couldn't remove {}", path.display()))?;
        }
        Ok(())
    }
}

pub fn is_enabled() -> bool {
    imp::is_enabled()
}

pub fn set(enabled: bool) -> Result<()> {
    imp::set(enabled)
}

/// Adds `--background` to a sign-in entry made by an older version.
pub fn refresh() {
    imp::refresh()
}

/// True when the operating system started this copy at sign-in (without a flag).
pub fn launched_at_sign_in() -> bool {
    imp::launched_at_sign_in()
}

#[cfg(all(test, not(windows)))]
mod tests {
    #[test]
    fn desktop_entry_quotes_the_path() {
        let e = super::imp::desktop_entry("/opt/My Apps/webwallpaper");
        assert!(e.contains("Exec=\"/opt/My Apps/webwallpaper\" --background\n"));
    }
}
