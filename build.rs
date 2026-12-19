use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.rc");
    println!("cargo:rerun-if-changed=windows/app.ico");
    // Theme store settings can be baked in at build time (see src/store.rs).
    for var in [
        "FIREBASE_API_KEY",
        "FIREBASE_PROJECT_ID",
        "FIREBASE_DATABASE_ID",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" {
        // The app icon, as resource 1.
        embed_resource::compile("windows/app.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
    if os == "windows" && target_env == "msvc" {
        // Embed windows/app.manifest (Windows 8+ support, per-monitor DPI).
        // The 24H2 desktop layer needs it; see src/platform/win32/desktop.rs.
        let manifest =
            PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("windows/app.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
    } else if os == "windows" {
        println!("cargo:warning=building without the app manifest; use the MSVC toolchain for Windows 11 24H2 support");
    }
}
