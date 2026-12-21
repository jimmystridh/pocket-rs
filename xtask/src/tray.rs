//! `cargo xtask tray-app`: builds `pocket-tray` and wraps it in `Pocket Tray.app`.
//!
//! macOS asks for Bluetooth on behalf of an app bundle, and only shows the request when
//! the bundle says why it wants it; `LSUIElement` keeps the app out of the Dock.
//!
//! Its icon is drawn in `assets/icon.svg`. After a change there, render it at 16, 32, 128,
//! 256 and 512 points, each at 1x and 2x, into an `AppIcon.iconset` folder (with
//! `rsvg-convert`, say), and make `assets/AppIcon.icns` of that with `iconutil -c icns`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail, ensure};

const NAME: &str = "Pocket Tray";
const IDENTIFIER: &str = "io.github.jimmystridh.pocket-tray";
const EXECUTABLE: &str = "pocket-tray";
const PACKAGE: &str = "pocket-voice-recorder-tray";
const ICON: &str = "AppIcon";

pub(crate) fn run(root: &Path, install: Option<PathBuf>) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "the tray app is built on macOS only"
    );
    let version = version(root)?;
    let status = cargo(root)
        .args(["build", "--release", "--locked", "-p", PACKAGE])
        .status()
        .context("could not run cargo")?;
    ensure!(status.success(), "cargo build failed");

    let bundle = root.join("target/release").join(format!("{NAME}.app"));
    if bundle.exists() {
        fs::remove_dir_all(&bundle).with_context(|| format!("removing {}", bundle.display()))?;
    }
    let macos = bundle.join("Contents/MacOS");
    fs::create_dir_all(&macos)?;
    fs::copy(
        root.join("target/release").join(EXECUTABLE),
        macos.join(EXECUTABLE),
    )
    .context("copying the binary")?;
    let resources = bundle.join("Contents/Resources");
    fs::create_dir_all(&resources)?;
    let icon = format!("{ICON}.icns");
    fs::copy(
        root.join("crates").join(PACKAGE).join("assets").join(&icon),
        resources.join(&icon),
    )
    .context("copying the icon")?;
    fs::write(bundle.join("Contents/Info.plist"), info_plist(&version))?;
    sign(&bundle)?;
    println!("built {}", bundle.display());

    if let Some(dir) = install {
        let target = dir.join(format!("{NAME}.app"));
        if target.exists() {
            fs::remove_dir_all(&target)
                .with_context(|| format!("removing {}", target.display()))?;
        }
        fs::create_dir_all(&dir)?;
        let status = Command::new("/usr/bin/ditto")
            .arg(&bundle)
            .arg(&target)
            .status()?;
        ensure!(status.success(), "copying to {} failed", target.display());
        println!("installed {}", target.display());
    }
    Ok(())
}

fn cargo(root: &Path) -> Command {
    let mut cargo = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo.current_dir(root);
    cargo
}

/// The app's version, from the end of its package id (`…#0.2.0` or `…@0.2.0`).
fn version(root: &Path) -> Result<String> {
    let output = cargo(root)
        .args(["pkgid", "-p", PACKAGE])
        .output()
        .context("could not run cargo")?;
    ensure!(output.status.success(), "cargo pkgid failed");
    let id = String::from_utf8(output.stdout)?;
    id.trim()
        .rsplit(['#', '@'])
        .next()
        .map(str::to_owned)
        .context("a package id without a version")
}

/// Ad-hoc signs the bundle, so its Bluetooth permission sticks to it.
fn sign(bundle: &Path) -> Result<()> {
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--identifier", IDENTIFIER])
        .arg(bundle)
        .status()
        .context("could not run codesign")?;
    if !status.success() {
        bail!("codesign failed");
    }
    Ok(())
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>{NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>{NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>{IDENTIFIER}</string>
    <key>CFBundleExecutable</key>
    <string>{EXECUTABLE}</string>
    <key>CFBundleIconFile</key>
    <string>{ICON}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>Pocket Tray talks to your Pocket recorder over Bluetooth to download recordings and read its battery.</string>
</dict>
</plist>
"#
    )
}
