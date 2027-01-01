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

Released versions are on the **Releases** page as
`webwallpaper-vX.Y.Z-windows-x64.zip` (and `-linux-x64.tar.gz` for Linux).
Between releases, every push builds a ready-to-run zip in GitHub Actions: open
the latest run under **Actions**, then download **webwallpaper-windows-x64**.
Unzip it anywhere and run `webwallpaper.exe`. A tray icon appears; right-click it to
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
   Every build also writes its log to `webwallpaper.log` next to the settings
   (`%APPDATA%\webwallpaper\webwallpaper.log` on Windows,
   `~/.config/webwallpaper/webwallpaper.log` on Linux).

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

## Making a release

Push a tag that starts with `v` and holds a version number, such as `v0.2.0`:

```sh
git tag v0.2.0
git push origin v0.2.0
```

The build workflow uses the tag as the app's version, builds both platforms
and puts the Windows zip and the Linux tarball on a GitHub release for that
tag, with notes made from the merged pull requests, along with the MSIX
package. If a release for the tag
already exists (for example one you wrote by hand), the files are added to it.

### MSIX packages and the Microsoft Store

Every Windows build also makes an MSIX package (the
**webwallpaper-windows-x64-msix** artifact; on a release, the `.msix` file).
It uses your app's identity from Partner Center (*Product management →
Product identity*), copied into `windows/msix/identity.json`; the package has
to match it exactly.

- With a code-signing certificate in the repository's secrets,
  `MSIX_CERTIFICATE` (the `.pfx` file as base64, e.g. from
  `[Convert]::ToBase64String([IO.File]::ReadAllBytes("cert.pfx"))`) and
  `MSIX_CERTIFICATE_PASSWORD`, the build makes `webwallpaper.msix`
  (`webwallpaper-vX.Y.Z-windows-x64.msix` on a release), signed with it. It
  installs straight from a download once Windows trusts the certificate, and
  it can go to the Store as long as the certificate's subject is your Partner
  Center publisher.
- Without a certificate, it makes `webwallpaper-store.msix`, unsigned. Only
  the Store can take it (the Store signs it on upload).

Store listing images (app tile icon, box art and poster) are in
`windows/msix/store-listing/`, made by `tools/make_icon.py` with the app icon.

Installed from a package, *Start at login* uses the package's startup task
(also shown under *Settings → Apps → Startup*), and settings and the log live
in the package's own copy of `%APPDATA%`. To build the packages yourself, run
`tools/make_msix.ps1` on Windows with the Windows SDK installed.

## The WebWallpaper window

Click the tray icon (or choose **Open WebWallpaper…** from its menu, or start
the app again) to open the window. It opens by itself the first time.

- **Browse:** the themes published on the WebWallpaper website. Search by
  name, author or tag, install with one click, then **Apply**.
- **Installed:** your themes. Apply or remove them, or install a theme `.zip`
  from a file.
- **Settings:** mute sound, zoom, show any web page instead of a theme, start
  when you sign in, and on Windows pause while a full-screen app or game is in
  front or while an app you list is open, and pick the desktop layer mode.
  Changes apply right away.

With more than one screen, an **Apply to** picker appears at the top: choose
a screen to give it its own theme or web page, or **All screens** to show the
same thing everywhere. Screens are numbered left to right.

Closing the window keeps the wallpaper running; quit from the tray menu.

**Pause during full-screen apps** (Windows): while an app window fills any
screen (a game, a full-screen video, or a window maximized over an auto-hidden
taskbar), the wallpaper on every screen is replaced by a still picture of
itself (also saved as `%TEMP%\webwallpaper\screen-N.png`) and the pages are
suspended, so they use no CPU or GPU. The app doesn't need to be the active
one, so a video left full screen on one monitor still pauses everything. The
wallpaper comes back live when the window closes, shrinks or is minimized.
Your Windows wallpaper setting isn't changed. The log file records which
window covered each screen.

**Pause while these apps are open** (Windows): the same pause, for as long as
an app on the list has a window open, even a small or minimized one. The list
starts with two Nintendo Switch emulators, Fritchii (`fritchii.exe`) and Eden
(`eden.exe`). **Choose a running app…** shows the apps running now to add from.
You can also type a program file name, with or without `.exe`, or paste the
program's full path. Remove them all to turn this off. An app that only sits in
the tray doesn't count until it opens a window, and Store apps that run inside
Windows' own app frame, like Calculator, never do. A theme you pick while an app
is open plays for 5 seconds before it pauses.

### Connecting to the theme store

The store reads the website's public Firestore catalog, so the app needs the
same Firebase settings as the website:

- **GitHub builds:** add `FIREBASE_API_KEY`, `FIREBASE_PROJECT_ID` and
  (if you use a named database) `FIREBASE_DATABASE_ID` as repository secrets
  under *Settings → Secrets and variables → Actions*. The build bakes them in.
- **Your own build:** set those variables before `cargo build`, or put them in
  a `.env` file in the settings folder (`%APPDATA%\webwallpaper\.env` or
  `~/.config/webwallpaper/.env`):

  ```ini
  FIREBASE_API_KEY=...
  FIREBASE_PROJECT_ID=...
  ```

Without them everything else works, and the Browse tab says the store isn't set up.

## Command line

```text
webwallpaper                    Run with the saved settings (opens the
                                window if it's already running)
webwallpaper --open             Also open the window
webwallpaper --theme <id>       Show an installed theme (and remember it)
webwallpaper --url <address>    Show a web page (and remember it)
webwallpaper --install <zip>    Install a theme .zip, then show it
webwallpaper --list             List installed themes and where they live
webwallpaper --diagnose         Print the desktop window layout
```

The tray menu opens the window, switches themes, reloads the page, opens the
themes folder and quits.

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

- Pausing during full-screen apps on Linux
- A Linux package (for now, unpack the tarball and run)
- Likes and download counts from the app (the store only allows signed-in users to change them)
