//! doctor: check the setup and say what to fix.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use pocket_voice_recorder::repair::remove_duplicates;
use pocket_voice_recorder::store::Sidecar;
use pocket_voice_recorder::wifi::host::{BackendKind, CommandOutput, System};
use pocket_voice_recorder::{
    Error, Firmware, FirmwareSupport, Pocket, SessionKey, Transport, group_thousands, same_address,
};
use serde_json::json;

use crate::cli::DoctorArgs;
use crate::config::Settings;
use crate::ui::{Style, Ui};
use crate::{Ctx, Exit, Platform};

/// The newest recordings checked for firmware 1.8.9's duplicates, and how much of each.
const REPAIR_SCAN_LIMIT: usize = 200;
const REPAIR_SCAN_BYTES: u64 = 64 * 1024;
const WEAK_SIGNAL_DBM: i16 = -85;
const LOW_BATTERY_PERCENT: u8 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Nothing to do.
    Ok,
    /// Optional, or for information.
    Info,
    /// Works, but something is off.
    Warn,
    /// A command that needs this will not work.
    Fail,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone)]
struct Check {
    area: &'static str,
    status: Status,
    message: String,
    fix: String,
}

fn check(area: &'static str, status: Status, message: impl Into<String>) -> Check {
    Check {
        area,
        status,
        message: message.into(),
        fix: String::new(),
    }
}

impl Check {
    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = fix.into();
        self
    }
}

fn check_config(path: &Path, exists: bool) -> Check {
    if !exists {
        return check(
            "Config",
            Status::Warn,
            format!("No config file at {}", path.display()),
        )
        .fix("Run: pocket setup  (or pocket pair for a reset device)");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = fs::metadata(path) {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return check(
                    "Config",
                    Status::Warn,
                    format!(
                        "{} is readable by others (mode {mode:o}); it holds your session \
                         key, which is also the device's WiFi password",
                        path.display()
                    ),
                )
                .fix(format!("chmod 600 '{}'", path.display()));
            }
        }
    }
    check("Config", Status::Ok, path.display().to_string())
}

fn check_device(settings: &Settings) -> Check {
    let Some(address) = settings.address.as_deref() else {
        return check("Device", Status::Fail, "No device address set")
            .fix("Run: pocket setup  (or pocket scan to find it)");
    };
    if !settings.has_key() {
        return check(
            "Device",
            Status::Fail,
            format!("Address {address}, but no session key"),
        )
        .fix("Run: pocket setup  (or pocket pair for a reset device)");
    }
    match settings.require_key() {
        Ok(key) if key.is_canonical() => check(
            "Device",
            Status::Ok,
            format!("Address {address}, session key set"),
        ),
        Ok(key) => check(
            "Device",
            Status::Warn,
            format!(
                "Address {address}; the session key is {} characters, where keys are 16 \
                 letters and digits",
                key.expose().chars().count()
            ),
        )
        .fix("Check the key: pocket setup"),
        Err(error) => {
            check("Device", Status::Fail, format!("{error:#}")).fix("Set it again: pocket setup")
        }
    }
}

/// `root/<date>/*.mp3`, newest name first.
/// The recordings in `root` and its date folders, whichever layout saved them.
fn recordings(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return found;
    };
    let is_mp3 = |p: &PathBuf| p.extension().is_some_and(|e| e == "mp3");
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            if is_mp3(&path) {
                found.push(path);
            }
            continue;
        }
        let Ok(files) = fs::read_dir(&path) else {
            continue;
        };
        found.extend(files.flatten().map(|f| f.path()).filter(is_mp3));
    }
    found.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    found
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".pocket-doctor-{}", std::process::id()));
    let ok = fs::File::create_new(&probe).is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

fn short(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn check_recordings(root: &Path) -> Vec<Check> {
    if !root.exists() {
        let creatable = root
            .ancestors()
            .skip(1)
            .find(|p| p.exists())
            .is_some_and(writable);
        return vec![if creatable {
            check(
                "Recordings",
                Status::Ok,
                format!("{} (created on the first download)", root.display()),
            )
        } else {
            check(
                "Recordings",
                Status::Fail,
                format!("{} does not exist and cannot be created", root.display()),
            )
            .fix("pocket config set output.directory <a folder you own>")
        }];
    }
    if !writable(root) {
        return vec![
            check(
                "Recordings",
                Status::Fail,
                format!("{} is not writable", root.display()),
            )
            .fix("Fix its permissions, or set output.directory to another folder"),
        ];
    }

    let files = recordings(root);
    let mut checks = vec![check(
        "Recordings",
        Status::Ok,
        format!("{}: {} recording(s)", root.display(), files.len()),
    )];

    let unverified: Vec<&PathBuf> = files
        .iter()
        .filter(|f| Sidecar::read(f).is_some_and(|s| !s.verified))
        .collect();
    if let Some(first) = unverified.first() {
        checks.push(
            check(
                "Recordings",
                Status::Warn,
                format!(
                    "{} download(s) could not be checked against the device's size (e.g. \
                     {}); they are never deleted from the device",
                    unverified.len(),
                    short(root, first)
                ),
            )
            .fix("The next download-all or watch downloads them again."),
        );
    }

    let affected: Vec<&PathBuf> = files
        .iter()
        .take(REPAIR_SCAN_LIMIT)
        .filter(|path| {
            // The duplicates come every ~4 KB, so the start of a file shows them.
            let mut head = Vec::new();
            fs::File::open(path)
                .and_then(|f| f.take(REPAIR_SCAN_BYTES).read_to_end(&mut head))
                .is_ok()
                && remove_duplicates(&head).changed()
        })
        .collect();
    if let Some(first) = affected.first() {
        checks.push(
            check(
                "Recordings",
                Status::Warn,
                format!(
                    "{} recording(s) have the firmware 1.8.9 duplicates that tick about once \
                     a second (e.g. {})",
                    affected.len(),
                    short(root, first)
                ),
            )
            .fix(format!("Run: pocket repair '{}'", root.display())),
        );
    }
    checks
}

/// Linux only: is there a powered adapter? Elsewhere the scan tells.
async fn check_adapter(system: &impl System) -> Option<Check> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let out = system
        .run(
            "bluetoothctl",
            &["--timeout", "3", "show"],
            Duration::from_secs(8),
        )
        .await;
    Some(adapter_status(&out))
}

/// What `bluetoothctl show` says about the adapter.
fn adapter_status(out: &CommandOutput) -> Check {
    if out.code == 127 {
        check(
            "Bluetooth",
            Status::Warn,
            "bluetoothctl not found; is BlueZ installed?",
        )
        .fix("Install BlueZ (the bluez package) and start bluetoothd.")
    } else if !out.success() && out.stdout.is_empty() {
        check("Bluetooth", Status::Warn, "bluetoothctl did not answer")
            .fix("Check that bluetoothd is running: systemctl status bluetooth")
    } else if !out.stdout.contains("Controller") {
        check("Bluetooth", Status::Fail, "No Bluetooth adapter found")
            .fix("Plug one in, or check rfkill list and systemctl status bluetooth.")
    } else if !out.stdout.contains("Powered: yes") {
        check("Bluetooth", Status::Fail, "The Bluetooth adapter is off")
            .fix("bluetoothctl power on  (and rfkill unblock bluetooth if it is blocked)")
    } else {
        check("Bluetooth", Status::Ok, "Adapter on")
    }
}

async fn check_scan<P: Platform>(ctx: &Ctx<'_, P>, seconds: u64) -> Check {
    let scanned = async {
        let transport = ctx.platform.transport().await?;
        Ok::<_, anyhow::Error>(transport.scan(Duration::from_secs(seconds)).await?)
    }
    .await;
    let found = match scanned {
        Ok(found) => found,
        Err(error) => {
            return check(
                "Bluetooth",
                Status::Fail,
                format!("Scanning failed: {error:#}"),
            )
            .fix(
                "On macOS, allow Bluetooth for your terminal in System Settings > Privacy & \
                 Security > Bluetooth. On Linux, check bluetoothd.",
            );
        }
    };
    let configured = ctx.settings.address.as_deref();
    if let Some(mine) = found
        .iter()
        .find(|a| configured.is_some_and(|c| same_address(&a.address, c)))
    {
        let weak = mine.rssi.is_some_and(|r| r < WEAK_SIGNAL_DBM);
        let signal = mine.rssi.map_or_else(|| "?".into(), |r| format!("{r} dBm"));
        let found = check(
            "Bluetooth",
            if weak { Status::Warn } else { Status::Ok },
            format!(
                "Found {} ({}), signal {signal}",
                mine.name.as_deref().unwrap_or("your Pocket"),
                mine.address
            ),
        );
        return if weak {
            found.fix("Weak signal: move the device closer for downloads.")
        } else {
            found
        };
    }
    let pockets: Vec<String> = found
        .iter()
        .filter(|a| a.is_likely_pocket())
        .map(|a| format!("{} ({})", a.name.as_deref().unwrap_or("?"), a.address))
        .collect();
    if !pockets.is_empty() {
        return check(
            "Bluetooth",
            Status::Warn,
            format!(
                "The configured device is not in range, but these are: {}",
                pockets.join(", ")
            ),
        )
        .fix("If that is yours: pocket config set device.address <address>");
    }
    check(
        "Bluetooth",
        Status::Warn,
        format!(
            "No Pocket in range after {seconds}s ({} other device(s) seen)",
            found.len()
        ),
    )
    .fix(
        "Press the button to wake it, and close the vendor app: the device takes one \
         connection at a time.",
    )
}

fn firmware_note(firmware: &Firmware) -> Check {
    match firmware.support() {
        FirmwareSupport::Full => check(
            "Firmware",
            Status::Ok,
            format!("{firmware}: everything works, WiFi transfer included"),
        ),
        FirmwareSupport::BleOnly => check(
            "Firmware",
            Status::Info,
            format!("{firmware}: Bluetooth works (slowly); WiFi transfer untested"),
        ),
        FirmwareSupport::Untested => check(
            "Firmware",
            Status::Warn,
            format!("{firmware} has not been tested"),
        )
        .fix(
            "Status and explore output in an issue would help: \
                 https://github.com/jimmystridh/pocket-rs/issues",
        ),
    }
}

async fn check_connect<P: Platform>(ctx: &Ctx<'_, P>) -> Vec<Check> {
    let (Some(address), Ok(key)) = (ctx.settings.address.as_deref(), ctx.settings.require_key())
    else {
        return vec![check(
            "Connection",
            Status::Info,
            "Skipped: no device configured",
        )];
    };
    let result = connect_and_read(ctx, address, &key).await;
    let (firmware, battery, storage) = match result {
        Ok(read) => read,
        Err(error) => {
            if matches!(error.downcast_ref::<Error>(), Some(Error::KeyRejected)) {
                return vec![
                    check(
                        "Connection",
                        Status::Fail,
                        "Connected, but the device refused the session key",
                    )
                    .fix(
                        "A reset device takes the first key it is sent: pocket pair. \
                         Otherwise, capture the key again (see the README).",
                    ),
                ];
            }
            let mut hint = "Wake the device and close the vendor app.".to_owned();
            if cfg!(target_os = "linux") {
                hint.push_str(
                    " After a device reset BlueZ can try Bluetooth Classic and time out; \
                     asking BlueZ for the LE bearer needs Experimental = true under \
                     [General] in /etc/bluetooth/main.conf on some BlueZ versions (restart \
                     bluetoothd after changing it).",
                );
            }
            return vec![
                check(
                    "Connection",
                    Status::Fail,
                    format!("Could not connect: {error:#}"),
                )
                .fix(hint),
            ];
        }
    };
    let mut checks = vec![check(
        "Connection",
        Status::Ok,
        format!(
            "Authenticated. Firmware {firmware}, battery {battery}%, {} of {} MB used",
            group_thousands(storage.used_mb()),
            group_thousands(storage.total_mb)
        ),
    )];
    checks.push(firmware_note(&firmware));
    if battery < LOW_BATTERY_PERCENT {
        checks.push(
            check("Connection", Status::Warn, format!("Battery at {battery}%"))
                .fix("Charge it before long downloads."),
        );
    }
    checks
}

async fn connect_and_read<P: Platform>(
    ctx: &Ctx<'_, P>,
    address: &str,
    key: &SessionKey,
) -> Result<(Firmware, u8, pocket_voice_recorder::Storage)> {
    let transport = ctx.platform.transport().await?;
    let pocket = Pocket::connect(transport, address, key).await?;
    let read = async {
        Ok::<_, Error>((
            pocket.firmware().await?,
            pocket.battery().await?,
            pocket.storage().await?,
        ))
    }
    .await;
    pocket.close().await;
    Ok(read?)
}

/// Whether the tool the WiFi transfer would use is there.
async fn check_wifi(settings: &Settings, system: &impl System) -> Check {
    let kind = settings.wifi_backend.resolve();
    let probe: Option<(&str, &[&str])> = match kind {
        BackendKind::NetworkManager => Some(("nmcli", &["--version"])),
        BackendKind::Netsh => Some(("netsh", &["wlan", "show", "interfaces"])),
        BackendKind::NetworkSetup => Some(("networksetup", &["-listallhardwareports"])),
        BackendKind::Manual | BackendKind::Auto => None,
    };
    let Some((program, args)) = probe else {
        return check(
            "WiFi",
            Status::Info,
            format!("{kind}: wifi-transfer asks you to join the device's network yourself"),
        );
    };
    let out = system.run(program, args, Duration::from_secs(5)).await;
    if out.code == 127 {
        return check(
            "WiFi",
            Status::Warn,
            format!("{program} not found; wifi-transfer cannot join the device's network"),
        )
        .fix("Install it, or pass --wifi manual and join the network yourself.");
    }
    if !out.success() {
        return check(
            "WiFi",
            Status::Warn,
            format!("{program} failed: {}", out.summary()),
        )
        .fix("Pass --wifi manual to join the device's network yourself.");
    }
    check("WiFi", Status::Ok, format!("{kind} ({program})"))
}

fn render(ui: &Ui, checks: &[Check]) -> Result<()> {
    let width = checks.iter().map(|c| c.area.len()).max().unwrap_or(0);
    for c in checks {
        let mark = match c.status {
            Status::Ok => ui.paint("✓", Style::Green),
            Status::Info => ui.paint("·", Style::Dim),
            Status::Warn => ui.paint("!", Style::Yellow),
            Status::Fail => ui.paint("✗", Style::Red),
        };
        ui.line(format!("{mark} {:width$}  {}", c.area, c.message));
        if c.status != Status::Ok {
            for line in c.fix.lines().filter(|l| !l.trim().is_empty()) {
                ui.line(format!(
                    "  {:width$}  {}",
                    "",
                    ui.paint(format!("→ {}", line.trim()), Style::Cyan)
                ));
            }
        }
    }
    let fails = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warns = checks.iter().filter(|c| c.status == Status::Warn).count();
    if fails + warns > 0 {
        ui.line(format!("\n{fails} problem(s), {warns} warning(s)."));
    } else {
        ui.line(ui.paint("\nAll good.", Style::Green));
    }
    ui.emit(&json!({
        "checks": checks.iter().map(|c| json!({
            "area": c.area,
            "status": c.status.name(),
            "message": c.message,
            "fix": c.fix,
        })).collect::<Vec<_>>(),
        "problems": fails,
        "warnings": warns,
    }));
    if fails > 0 {
        return Err(Exit::Failed.into());
    }
    Ok(())
}

/// The config does not parse: say so, and how to fix it.
pub fn broken_config(ui: &Ui, path: &Path, error: &anyhow::Error) -> Result<()> {
    render(
        ui,
        &[check(
            "Config",
            Status::Fail,
            format!("{} does not parse: {error:#}", path.display()),
        )
        .fix("Fix the file by hand, or move it aside and run: pocket setup")],
    )
}

pub async fn run<P: Platform>(ctx: &mut Ctx<'_, P>, args: &DoctorArgs) -> Result<()> {
    ctx.step_aside().await?;
    let ui = ctx.ui.clone();
    let mut checks = vec![
        check(
            "Version",
            Status::Ok,
            format!("pocket {}", env!("CARGO_PKG_VERSION")),
        ),
        check_config(ctx.file.path(), ctx.file.exists()),
        check_device(&ctx.settings),
    ];
    checks.extend(check_recordings(&ctx.settings.output_dir(None, &ctx.vars)));
    checks.push(check_wifi(&ctx.settings, ctx.platform.system()).await);
    let adapter = check_adapter(ctx.platform.system()).await;
    let adapter_ok = adapter.as_ref().is_none_or(|a| a.status == Status::Ok);
    checks.extend(adapter);
    if adapter_ok {
        if !args.no_scan {
            ui.note("Scanning for the device (8s)...");
            checks.push(
                ctx.interruptible(async { Ok(check_scan(ctx, 8).await) })
                    .await?,
            );
        }
        if args.connect {
            checks.extend(
                ctx.interruptible(async { Ok(check_connect(ctx).await) })
                    .await?,
            );
        }
    }
    render(&ui, &checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: i32, stdout: &str) -> (Status, String) {
        let out = if code == 0 {
            CommandOutput::ok(stdout)
        } else {
            CommandOutput::failed(code, "")
        };
        let check = adapter_status(&out);
        (check.status, check.message)
    }

    #[test]
    fn the_adapter_check_reads_bluetoothctl() {
        let powered = "Controller 00:11:22:33:44:55 (public)\n\tPowered: yes\n";
        assert_eq!(status(0, powered).0, Status::Ok);
        let off = "Controller 00:11:22:33:44:55 (public)\n\tPowered: no\n";
        assert_eq!(
            status(0, off),
            (Status::Fail, "The Bluetooth adapter is off".into())
        );
        assert_eq!(
            status(0, ""),
            (Status::Fail, "No Bluetooth adapter found".into())
        );
        assert_eq!(status(127, "").0, Status::Warn);
        assert_eq!(status(1, "").0, Status::Warn);
    }
}
