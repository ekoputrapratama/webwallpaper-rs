# webwallpaper-rs

Live web wallpapers for **Windows and Linux**, written in Rust. Any web page,
HTML5 animation or WebGL shader becomes your desktop background, drawn
**behind the desktop icons**.

It uses the same theme format as
[webkit_wallpaper](https://github.com/ekoputrapratama/webkit_wallpaper) and
[webwallpaper-kde](https://github.com/ekoputrapratama/webwallpaper-kde), so
themes from the WebWallpaper store work as they are.

| Platform | How it gets behind the icons | Web engine |
| --- | --- | --- |
| Windows 10, Windows 11 before 24H2 | Child of the wallpaper `WorkerW` | WebView2 |
| Windows 11 24H2 and later | Layered child of `Progman`, right under the icon view | WebView2 |
| Linux, Wayland (KDE Plasma 6, Hyprland, Sway, COSMIC, wlroots) | `wlr-layer-shell` background layer | WebKitGTK |
| Linux, X11 | Window of type `_NET_WM_WINDOW_TYPE_DESKTOP` | WebKitGTK |
| GNOME on Wayland | Not supported yet (GNOME doesn't give apps a background layer) | |

## Windows

### Get a build

Every push builds a ready-to-run zip in GitHub Actions: open the latest run
under **Actions**, then download **webwallpaper-windows-x64**. Unzip it
anywhere and run `webwallpaper.exe`. A tray icon appears; right-click it to
pick a theme or quit.

WebView2 comes with Windows 11 and current Windows 10. If the app says
WebView2 is missing, install the *Evergreen Runtime* from Microsoft.

### Build it yourself

1. Install Rust from <https://rustup.rs> (keep the default MSVC toolchain; the
   installer offers the Visual Studio C++ build tools if they're missing).
2. In this folder:

   ```powershell
   cargo run --release
   ```

   A debug build (`cargo run`) keeps a console window open with the logs,
   which is handy while testing. Add `$env:RUST_LOG="debug"` for more detail.

### If nothing shows on the desktop

Run this from a terminal and keep the output:

```powershell
webwallpaper.exe --diagnose
```

It prints the desktop window tree before and after the app asks Explorer for
the wallpaper layer, and which layout it picked. You can also force a layout:

```powershell
webwallpaper.exe --windows-mode raised    # Windows 11 24H2+
webwallpaper.exe --windows-mode classic   # Windows 10 / older Windows 11
webwallpaper.exe --windows-mode auto      # back to automatic
```

## Linux

```bash
# Debian / Ubuntu build dependencies
sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev \
  libayatana-appindicator3-dev libxdo-dev
# Wayland also needs the layer-shell library at run time
sudo apt install libgtk-layer-shell0     # Arch: pacman -S gtk-layer-shell

cargo run --release
```

On KDE Plasma, the [webwallpaper-kde](https://github.com/ekoputrapratama/webwallpaper-kde)
plugin integrates more tightly (it's a real Plasma wallpaper); this app is for
the other desktops and for X11.

## Using it

```text
webwallpaper                    Run with the saved settings
webwallpaper --theme <id>       Show an installed theme (and remember it)
webwallpaper --url <address>    Show a web page (and remember it)
webwallpaper --install <zip>    Install a theme .zip, then show it
webwallpaper --list             List installed themes and where they live
webwallpaper --diagnose         Print the desktop window layout
```

The tray menu switches themes, reloads the page, opens the themes folder and
quits.

### Where things live

| | Windows | Linux |
| --- | --- | --- |
| Your themes | `%APPDATA%\webwallpaper\themes` | `~/.local/share/webwallpaper/themes` |
| Settings | `%APPDATA%\webwallpaper\config.json` | `~/.config/webwallpaper/config.json` |
| Also scanned | `themes\` next to the exe | `themes/` next to the binary, `~/.local/share/webkit_wallpaper/themes`, `/usr/share/webwallpaper/themes`, `/usr/share/webkit_wallpaper/themes` |

### Theme format

A theme is a folder with a `<folder-name>.theme` file and the page it points to:

```ini
[Theme]
Name=Ocean Waves
Description=Calming CSS-animated ocean gradient
Author=WebWallpaper
Version=1.0
Thumbnail=thumbnail.svg
Entry=index.html
```

Theme files are served from `wallpaper://localhost/` (Linux) or
`http://wallpaper.localhost/` (Windows) rather than `file://`, so `fetch()`,
ES modules and WebGL textures load the same way they do on a website. Videos
and audio may autoplay.

## How the Windows part works

See [`src/platform/win32/desktop.rs`](src/platform/win32/desktop.rs) for the
full notes. In short:

1. Find `Progman` and send it the undocumented message `0x052C`, which makes
   Explorer put the wallpaper in its own `WorkerW` window.
2. **Classic layout:** the icons move to a top-level `WorkerW`; the wallpaper
   `WorkerW` is the next top-level window. We create our window as its child.
3. **24H2 layout:** the icons stay in `Progman` and the wallpaper `WorkerW`
   becomes a child of `Progman`. We create our window as a child of `Progman`,
   insert it right under `SHELLDLL_DefView`, and make it layered with full
   alpha before showing it. DWM doesn't draw a plain child there, and Windows
   only allows layered child windows for apps whose manifest declares
   Windows 8+ support, which `windows/app.manifest` does.
4. Every 2 seconds the app checks that Explorer hasn't restarted, that the
   monitors haven't changed and that it's still under the icons, and rebuilds
   if needed.
5. WebView2 gets `--disable-features=CalculateNativeWinOcclusion` and related
   flags. Otherwise Chromium decides the page is hidden behind the icon window
   and stops drawing it.

## Not done yet

- Pausing while a full-screen app or game runs
- Start with Windows / log-in
- Browsing and installing from the online theme store
- Per-monitor themes
