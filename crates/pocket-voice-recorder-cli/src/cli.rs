//! The command line, as clap types.

#![allow(
    clippy::doc_markdown,
    reason = "doc comments here are clap's help text, shown as written"
)]

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Talk to a Pocket AI voice recorder without the vendor app or cloud: pair it, read
/// its status, list, download and delete recordings over Bluetooth LE or its WiFi.
#[derive(Debug, Parser)]
#[command(name = "pocket", version, max_term_width = 100)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,

    #[command(subcommand)]
    pub command: Command,
}

/// `pocket record`.
#[derive(Debug, Subcommand)]
pub enum RecordCommand {
    /// Start a recording.
    Start,
    /// Pause the recording.
    Pause,
    /// Resume the paused recording.
    Resume,
    /// Stop the recording. A running agent downloads it right away.
    Stop,
    /// Write the recording to stdout or a file as it is made, until it stops.
    ///
    /// The device streams a recording to a connected client as it records it, byte for
    /// byte the file it becomes. Waits for a recording to start if none is under way.
    Listen(ListenArgs),
}

/// `pocket record listen`.
#[derive(Debug, Args)]
pub struct ListenArgs {
    /// Write here instead of stdout.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Begin with what a running agent's live copy already holds, so the output is the
    /// recording from its start.
    #[arg(long)]
    pub from_start: bool,
}

/// `pocket agent`.
#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// Run the agent here until interrupted.
    ///
    /// Live copies go to the state folder (live/ beside the device lock) and are removed
    /// once their verified downloads are saved.
    Run(AgentRunArgs),
    /// Show what the running agent knows.
    Status,
    /// Download what is new now.
    Sync,
    /// Let go of the device, so the phone app can connect, until `pocket agent reconnect`.
    Release,
    /// Look for the device again now.
    Reconnect,
}

/// `pocket agent run`.
#[derive(Debug, Args)]
pub struct AgentRunArgs {
    /// Delete recordings from the device once their verified copies are saved.
    #[arg(long)]
    pub delete_after: bool,

    /// Save here instead of the output folder.
    #[arg(short, long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
}

/// Options every command takes.
#[derive(Debug, Args)]
pub struct Global {
    /// The config file [env: POCKET_CONFIG] [default:
    /// $XDG_CONFIG_HOME/pocket-voice-recorder/config.toml].
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// The device's Bluetooth address, a UUID on macOS [env: POCKET_ADDRESS].
    #[arg(long, global = true, value_name = "ADDRESS")]
    pub address: Option<String>,

    /// The session key [env: POCKET_SESSION_KEY]. Prefer the config file or the
    /// environment: a key on the command line shows in the process list.
    #[arg(long, global = true, value_name = "KEY")]
    pub key: Option<String>,

    /// Print results as JSON on stdout.
    #[arg(long, global = true)]
    pub json: bool,

    /// Log more (-v: what happens, -vv: the protocol).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
}

/// What to do.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Set up this machine: find the device, its session key, where recordings go.
    Setup,
    /// Show or edit the configuration.
    Config(ConfigArgs),
    /// Look for Bluetooth devices nearby.
    Scan(ScanArgs),
    /// Pair a freshly reset Pocket with a new session key, without the vendor app.
    ///
    /// After a hardware reset the device takes the first session key it is sent and
    /// refuses every other one from then on. To reset: triple-click the side button (the
    /// LED blinks red), then press and hold it until the red blinking stops; the LED then
    /// pulses blue.
    ///
    /// The key is saved to the config before it is sent, and the previous config is
    /// backed up next to it. The vendor app pairs the same way, so a device paired here
    /// is not reachable from the app (or other tools) until it is reset and paired there.
    Pair(PairArgs),
    /// Show battery, firmware, storage, state, the side switch and the recording under way.
    Status(StatusArgs),
    /// Start, pause, resume or stop a recording, or listen to it as it is made.
    ///
    /// The recording is made in the mode the side switch is in: conversation (named
    /// YYYYMMDDHHmmss) or call (named PH + YYMMDDHHmmss).
    #[command(subcommand)]
    Record(RecordCommand),
    /// Follow what the device reports until interrupted: recordings started, paused,
    /// resumed and stopped (on the device or from here), the side switch, the battery.
    Events,
    /// Keep the device connected, as the vendor app does, and share the connection.
    ///
    /// The agent (also run by the menu bar app) follows the device: it writes each
    /// recording to a live copy as it is made, downloads it when it stops, and reconnects
    /// when the device comes back in range. While it runs, other `pocket` commands go
    /// through it instead of connecting themselves.
    #[command(subcommand)]
    Agent(AgentCommand),
    /// The device clock.
    #[command(subcommand)]
    Time(TimeCommand),
    /// Show or switch USB mass storage mode.
    Usb(UsbArgs),
    /// List the recordings on the device, and which have a local copy.
    List(ListArgs),
    /// Download one recording over Bluetooth.
    Download(DownloadArgs),
    /// Download every recording not downloaded yet, over Bluetooth.
    #[command(visible_alias = "sync")]
    DownloadAll(DownloadAllArgs),
    /// Delete recordings from the device. This cannot be undone.
    ///
    /// One recording with --date and --timestamp, or with --downloaded every recording
    /// with a verified local copy; recordings without one are kept.
    Delete(DeleteArgs),
    /// Wait for the device and download new recordings whenever it is around.
    ///
    /// Runs until interrupted. Checks for the device every --interval seconds, and backs
    /// off to five minutes while it is away.
    Watch(WatchArgs),
    /// Download over the device's WiFi (firmware 1.7 and 1.8), about 1 MB/s.
    ///
    /// Raises the device's access point over Bluetooth, moves this machine's WiFi onto
    /// it, downloads, and puts this machine's WiFi back, also after errors and Ctrl-C.
    /// While it runs, this machine has no internet over WiFi.
    #[command(name = "wifi-transfer")]
    WifiTransfer(WifiTransferArgs),
    /// Sweep the device's access point for listening sockets (a diagnostic).
    ///
    /// For firmware other than 1.7 and 1.8; on those the transfer socket is TCP 8475.
    /// Join the device's WiFi first: this does not raise the access point.
    #[command(name = "wifi-discover")]
    WifiDiscover(WifiDiscoverArgs),
    /// Remove firmware 1.8.9's duplicated fragments from recordings saved by other tools.
    ///
    /// Those files have a repeated 192-byte fragment about every 4 KB, heard as a tick
    /// about once a second. Takes files or folders (every .mp3 below them). Files without
    /// the problem are left untouched.
    Repair(RepairArgs),
    /// Check the setup and say what to fix.
    Doctor(DoctorArgs),
    /// List the device's GATT services and characteristics.
    Explore,
    /// Print every notification the device sends for a while.
    Sniff(SniffArgs),
    /// Write to a characteristic and print what comes back.
    Probe(ProbeArgs),
    /// Print a shell completion script.
    Completions(CompletionsArgs),
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: Option<ConfigAction>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Show the configuration, secrets hidden (the default).
    Show,
    /// Print the config file's path.
    Path,
    /// Print one value.
    Get {
        /// The key, e.g. device.address.
        key: String,
    },
    /// Set one value.
    Set {
        /// The key, e.g. output.directory.
        key: String,
        /// The value.
        value: String,
    },
    /// Remove one value.
    Unset {
        /// The key.
        key: String,
    },
}

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// How long to listen, in seconds.
    #[arg(long, default_value_t = 10.0)]
    pub timeout: f64,
    /// List every device, not only ones that look like a Pocket.
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct PairArgs {
    /// Pair with this key instead of a new random one (16 letters and digits).
    #[arg(long = "new-key", value_name = "KEY")]
    pub new_key: Option<String>,
    /// Replace a configured device without asking.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Also set the device clock to this machine's (in UTC, as the vendor app does).
    #[arg(long)]
    pub sync_time: bool,
}

#[derive(Debug, Subcommand)]
pub enum TimeCommand {
    /// Set the device clock to this machine's, in UTC. Recordings are named after it.
    Sync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UsbMode {
    On,
    Off,
    Status,
}

#[derive(Debug, Args)]
pub struct UsbArgs {
    /// What to do.
    #[arg(value_enum, default_value_t = UsbMode::Status)]
    pub mode: UsbMode,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only this date (YYYY-MM-DD).
    #[arg(long)]
    pub date: Option<String>,
    /// Where downloads are, to show which have a copy [default: the configured folder].
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Run this shell command after each saved recording, with POCKET_FILE, POCKET_DATE,
    /// POCKET_TIMESTAMP, POCKET_DURATION_S, POCKET_SHA256, POCKET_VERIFIED and
    /// POCKET_TRANSPORT set. A failure is reported but does not stop the run.
    #[arg(long, value_name = "COMMAND")]
    pub exec: Option<String>,
}

#[derive(Debug, Args)]
pub struct DownloadArgs {
    /// The recording's date folder (YYYY-MM-DD).
    #[arg(long)]
    pub date: String,
    /// The recording's name, as `list` shows it.
    #[arg(long)]
    pub timestamp: String,
    /// Save here instead of the output folder. The sidecar goes next
    /// to it; `delete --downloaded` only looks in the output folder.
    #[arg(long, short)]
    pub output: Option<PathBuf>,
    /// Where downloads go [default: the configured folder].
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
    #[command(flatten)]
    pub exec: ExecArgs,
}

#[derive(Debug, Args)]
pub struct SelectionArgs {
    /// Only recordings from this date folder on (YYYY-MM-DD, the device's UTC date).
    #[arg(long)]
    pub since: Option<String>,
    /// Where downloads go [default: the configured folder].
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DownloadAllArgs {
    #[command(flatten)]
    pub selection: SelectionArgs,
    /// Download recordings that already have a copy again.
    #[arg(long)]
    pub overwrite: bool,
    /// Afterwards, delete every recording with a verified local copy from the device.
    #[arg(long)]
    pub delete_after: bool,
    #[command(flatten)]
    pub exec: ExecArgs,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// The recording's date folder, with --timestamp.
    #[arg(long, requires = "timestamp", conflicts_with = "downloaded")]
    pub date: Option<String>,
    /// The recording's name, with --date.
    #[arg(long, requires = "date")]
    pub timestamp: Option<String>,
    /// Every recording with a verified copy in the output folder.
    #[arg(long, required_unless_present = "date")]
    pub downloaded: bool,
    /// With --downloaded: only recordings from this date folder on.
    #[arg(long, conflicts_with = "date")]
    pub since: Option<String>,
    /// With --downloaded: where the copies are [default: the configured folder].
    #[arg(long, value_name = "DIR", conflicts_with = "date")]
    pub output_dir: Option<PathBuf>,
    /// Do not ask for confirmation.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Seconds between checks while the device is around.
    #[arg(long, default_value_t = 60.0)]
    pub interval: f64,
    #[command(flatten)]
    pub selection: SelectionArgs,
    #[command(flatten)]
    pub exec: ExecArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WifiBackendArg {
    Auto,
    Networkmanager,
    Netsh,
    Networksetup,
    Manual,
}

#[derive(Debug, Args)]
pub struct WifiTransferArgs {
    /// One recording's date folder, with --timestamp.
    #[arg(long, requires = "timestamp")]
    pub date: Option<String>,
    /// One recording's name, with --date.
    #[arg(long, requires = "date")]
    pub timestamp: Option<String>,
    /// For one recording: save here instead of the output folder.
    #[arg(long, short, requires = "date")]
    pub output: Option<PathBuf>,
    #[command(flatten)]
    pub selection: SelectionArgs,
    /// Download recordings that already have a copy again.
    #[arg(long)]
    pub overwrite: bool,
    /// How to join the device's network [default: from the config, else by OS].
    #[arg(long, value_enum)]
    pub wifi: Option<WifiBackendArg>,
    /// The WiFi interface [default: from the config, else the first one].
    #[arg(long)]
    pub iface: Option<String>,
    /// Run on firmware other than 1.7 and 1.8.
    #[arg(long)]
    pub force: bool,
    /// Afterwards, delete every recording with a verified local copy from the device.
    #[arg(long, conflicts_with = "date")]
    pub delete_after: bool,
    #[command(flatten)]
    pub exec: ExecArgs,
}

#[derive(Debug, Args)]
pub struct WifiDiscoverArgs {
    /// The host to sweep.
    #[arg(long, default_value = "192.168.200.1")]
    pub host: std::net::Ipv4Addr,
    /// The first port.
    #[arg(long, default_value_t = 1)]
    pub start_port: u16,
    /// The last port.
    #[arg(long, default_value_t = 65535)]
    pub end_port: u16,
    /// Sweep even when this machine is not on the host's subnet.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct RepairArgs {
    /// Files or folders.
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
    /// Report what would change; write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Do not keep the original as <name>.mp3.orig.
    #[arg(long)]
    pub no_backup: bool,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Skip the Bluetooth scan for the device.
    #[arg(long)]
    pub no_scan: bool,
    /// Also connect and authenticate, as every device command does.
    #[arg(long)]
    pub connect: bool,
}

#[derive(Debug, Args)]
pub struct SniffArgs {
    /// How long to listen, in seconds.
    #[arg(long, default_value_t = 30)]
    pub duration: u64,
    /// Also subscribe to the UART RX characteristic (FFD2), which drops the connection
    /// on firmware 1.8.
    #[arg(long)]
    pub uart: bool,
    /// Save the busiest stream here (MP3 audio is trimmed to its first frame).
    #[arg(long, value_name = "PATH")]
    pub dump: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ProbeArgs {
    /// The characteristic to write: a UUID, or its short form as explore shows it
    /// [default: the command characteristic, 001120A3; with --sweep: every writable one].
    #[arg(long = "char", value_name = "UUID")]
    pub characteristic: Option<String>,
    /// What to write: text, or hex with a 0x prefix [default: APP&BAT; with --sweep:
    /// upstream's list of probe bytes].
    #[arg(long)]
    pub data: Option<String>,
    /// Seconds to wait for notifications after each write.
    #[arg(long, default_value_t = 3.0)]
    pub wait: f64,
    /// Try every payload on every writable characteristic (or --char), over a fresh
    /// connection per characteristic, as upstream's prober does.
    #[arg(long)]
    pub sweep: bool,
    /// Do not send the session key first. Without it the device answers nothing on
    /// the command characteristic.
    #[arg(long)]
    pub no_auth: bool,
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// The shell.
    pub shell: clap_complete::Shell,
}
