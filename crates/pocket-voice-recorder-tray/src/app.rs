//! The menu bar item, on the main thread, fed by the agent on a tokio runtime.
//!
//! The agent keeps the Pocket connected as the vendor app does: it follows what the
//! device reports, writes each recording to a live copy as it is made, downloads it when
//! it stops, and serves `pocket` commands over its socket. Its status is posted to the
//! main queue, where the menu and icon are redrawn. Menu clicks arrive there too; what
//! they ask of the device runs on the runtime, through the agent's connection.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use dispatch2::DispatchQueue;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSAppearanceCustomization as _,
    NSApplication, NSApplicationActivationPolicy, NSFont,
};
use objc2_foundation::{NSArray, NSString};
use pocket_voice_recorder::agent::hub::Credentials;
use pocket_voice_recorder::agent::socket::{SocketTransport, serve};
use pocket_voice_recorder::agent::{
    Agent, AgentConfig, AgentEvent, AgentHandle, AgentStatus, DeviceInfo,
};
use pocket_voice_recorder::ble::{BleLink, BleTransport};
use pocket_voice_recorder::cleanup::delete_recordings;
use pocket_voice_recorder::download::FetchOptions;
use pocket_voice_recorder::sync::download_each;
use pocket_voice_recorder::wifi::TcpDialer;
use pocket_voice_recorder::wifi::host::{Auto, BackendKind, RealSystem};
use pocket_voice_recorder::{Recording, Timing};
use pocket_voice_recorder_cli::{Configured, Vars, configured, credential_source};
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::history::{self, Entry};
use crate::icon::{self, Face, Ink};
use crate::login;
use crate::menu::{self, LinkAction, LoginItem, Snapshot};
use crate::notify::{Click, Notifier};
use crate::prefs::Prefs;

/// How many recent recordings the menu lists.
const HISTORY: usize = 10;
/// How often the menu is redrawn without news: every second while recording, for the
/// time, and every half minute otherwise, for "N min ago".
const TICK_RECORDING: Duration = Duration::from_secs(1);
const TICK_IDLE: Duration = Duration::from_secs(30);
/// The least time between two redraws for news, so a download's progress does not flood
/// the main thread.
const SETTLE: Duration = Duration::from_millis(250);
/// Between attempts to reach Bluetooth when it is off or not allowed.
const BLUETOOTH_RETRY: Duration = Duration::from_secs(30);
/// How long quitting waits for this Mac to be back on its own WiFi.
const WIFI_RESTORE: Duration = Duration::from_secs(60);

/// The dark menu bar's appearance.
const DARK_AQUA: &str = "NSAppearanceNameDarkAqua";

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static AGENT: OnceLock<Running> = OnceLock::new();
static PREFS: OnceLock<Mutex<(PathBuf, Prefs)>> = OnceLock::new();
/// Ends a download over WiFi early.
static STOP_WIFI: tokio::sync::Notify = tokio::sync::Notify::const_new();

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static NOTIFIER: RefCell<Option<Notifier>> = const { RefCell::new(None) };
}

/// The agent, once started.
struct Running {
    handle: AgentHandle<BleLink>,
    transport: BleTransport,
    setup: Configured,
}

/// News for the menu.
enum Update {
    Status(Box<AgentStatus>),
    History(Vec<Entry>),
    Problem(Option<String>),
}

pub fn run() -> ExitCode {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("pocket-tray must start on the main thread");
        return ExitCode::FAILURE;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let vars = Vars::from_env();
    let setup = configured(&vars);
    let prefs_path = match &setup {
        Ok(setup) => Prefs::path(&setup.lock_path),
        Err(_) => vars
            .lock_path()
            .map_or_else(|_| PathBuf::from("tray.json"), |lock| Prefs::path(&lock)),
    };
    let prefs = Prefs::load(&prefs_path);
    let _ = PREFS.set(Mutex::new((prefs_path, prefs.clone())));

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("pocket-agent")
        .enable_all()
        .build()
    {
        Ok(runtime) => RUNTIME.get_or_init(|| runtime),
        Err(error) => {
            tracing::error!(%error, "could not start the async runtime");
            return ExitCode::FAILURE;
        }
    };

    let folder = setup.as_ref().ok().map(|s| s.store.root().to_owned());
    let history_root = folder.clone();
    let snapshot = Snapshot {
        remembered: prefs.device.clone(),
        problem: setup.as_ref().err().map(|error| format!("{error:#}")),
        ..Snapshot::default()
    };

    // The status item can only be made once the app is running.
    let delete_after = prefs.delete_after;
    DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let ui = match Ui::new(mtm, snapshot, folder, delete_after) {
            Ok(ui) => ui,
            Err(error) => {
                tracing::error!("{error:#}");
                std::process::exit(1);
            }
        };
        UI.with(|cell| *cell.borrow_mut() = Some(ui));
        NOTIFIER.with(|cell| *cell.borrow_mut() = Some(Notifier::start()));
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            clicked(&event.id);
        })));
    });

    // Reading the folder can wait on the user allowing access to it (it is often in
    // Documents), which must not hold up the menu bar item.
    if let Some(root) = history_root {
        runtime.spawn_blocking(move || post(Update::History(history::recent(&root, HISTORY))));
    }
    if let Ok(setup) = setup {
        runtime.spawn(start(setup, delete_after));
    }

    app.run();
    ExitCode::SUCCESS
}

/// Starts the agent and follows it.
async fn start(setup: Configured, delete_after: bool) {
    if SocketTransport::probe(&setup.agent_socket).await.is_some() {
        post(Update::Problem(Some(
            "another agent is running (`pocket agent run`); stop it, then reopen Pocket Tray"
                .into(),
        )));
        return;
    }
    let transport = loop {
        match BleTransport::new().await {
            Ok(transport) => break transport,
            Err(error) => {
                post(Update::Problem(Some(format!("Bluetooth: {error}"))));
                tokio::time::sleep(BLUETOOTH_RETRY).await;
            }
        }
    };
    post(Update::Problem(None));

    let mut config = AgentConfig::new(
        setup.address.clone(),
        setup.key.clone(),
        setup.store.clone(),
        setup.live_dir.clone(),
    );
    config.delete_after = delete_after;
    config.lock_path = Some(setup.lock_path.clone());
    config.credentials = Some(credential_source(
        Vars::from_env(),
        setup.config_path.clone(),
        None,
        None,
    ));
    let (agent, handle) = Agent::new(transport.clone(), config);
    tokio::spawn(agent.run());

    let server = handle.clone();
    let socket = setup.agent_socket.clone();
    tokio::spawn(async move {
        if let Err(error) = serve(server, &socket).await {
            tracing::warn!(%error, "pocket commands cannot reach the agent");
        }
    });
    tokio::spawn(follow_events(handle.clone(), setup.store.root().to_owned()));
    let status = handle.clone();
    let _ = AGENT.set(Running {
        handle,
        transport,
        setup,
    });
    follow_status(&status).await;
}

/// Posts the agent's status as it changes, and on a tick for the clock.
async fn follow_status(handle: &AgentHandle<BleLink>) {
    let mut status = handle.status();
    let mut remembered: Option<DeviceInfo> = None;
    let mut offered = HashSet::new();
    loop {
        let current = status.borrow_and_update().clone();
        remember(current.device.as_ref(), &mut remembered);
        offer_wifi(&current, &mut offered);
        let tick = if current.recording.is_some() {
            TICK_RECORDING
        } else {
            TICK_IDLE
        };
        post(Update::Status(Box::new(current)));
        tokio::time::sleep(SETTLE).await;
        tokio::select! {
            changed = status.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(tick.saturating_sub(SETTLE)) => {}
        }
    }
}

/// Saves the device as seen, for the next start, when that changed.
fn remember(device: Option<&DeviceInfo>, remembered: &mut Option<DeviceInfo>) {
    let Some(device) = device else { return };
    if remembered.as_ref() == Some(device) {
        return;
    }
    *remembered = Some(device.clone());
    save(|prefs| prefs.device = Some(device.clone()));
}

/// Offers WiFi for what would take Bluetooth long, once for each recording.
fn offer_wifi(status: &AgentStatus, offered: &mut HashSet<String>) {
    let Some(offer) = menu::wifi_offer(status) else {
        return;
    };
    if offer.names.iter().all(|name| offered.contains(name)) {
        return;
    }
    offered.extend(offer.names);
    notify(&offer.title, &offer.body, Click::DownloadOverWifi);
}

/// Tells the user what the agent did.
async fn follow_events(handle: AgentHandle<BleLink>, root: PathBuf) {
    use tokio::sync::broadcast::error::RecvError;
    let mut events = handle.events();
    loop {
        match events.recv().await {
            Ok(AgentEvent::Saved {
                name,
                path,
                duration_s,
                verified,
            }) => {
                saved(&name, &path, duration_s, verified);
                post(Update::History(history::recent(&root, HISTORY)));
            }
            Ok(AgentEvent::Problem(problem)) => notify("Pocket", &problem, Click::Nothing),
            Ok(AgentEvent::LowBattery(percent)) => notify(
                "Pocket battery low",
                &format!("{percent}% left. Charge it soon."),
                Click::Nothing,
            ),
            Ok(_) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

fn saved(name: &str, path: &Path, duration_s: u32, verified: bool) {
    let mut body = format!("{name}, {}", menu::clock(duration_s));
    if !verified {
        body.push_str(", not verified against the size the Pocket gave");
    }
    body.push_str(". Click to show it in Finder.");
    notify("Recording saved", &body, Click::Reveal(path.to_owned()));
}

/// Posts a notification, from any thread.
fn notify(title: &str, body: &str, click: Click) {
    let (title, body) = (title.to_owned(), body.to_owned());
    DispatchQueue::main().exec_async(move || {
        NOTIFIER.with(|cell| {
            if let Some(notifier) = cell.borrow_mut().as_mut() {
                notifier.post(&title, &body, &click);
            }
        });
    });
}

/// Redraws the menu with news, on the main thread.
fn post(update: Update) {
    DispatchQueue::main().exec_async(move || {
        UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.update(update);
            }
        });
    });
}

fn save(change: impl FnOnce(&mut Prefs)) {
    let Some(Ok(mut guard)) = PREFS.get().map(Mutex::lock) else {
        return;
    };
    let (path, prefs) = &mut *guard;
    change(prefs);
    if let Err(error) = prefs.save(path) {
        tracing::warn!(%error, "could not save {}", path.display());
    }
}

/// What a click asks of the device, through the agent.
#[derive(Debug, Clone)]
enum DeviceAction {
    Start,
    Pause,
    Resume,
    Stop,
    SetClock,
    Usb(bool),
    Download(Recording),
    DownloadOverWifi,
    Delete(Recording),
}

impl DeviceAction {
    fn failed(&self) -> String {
        match self {
            Self::Start => "Could not start recording".into(),
            Self::Pause => "Could not pause".into(),
            Self::Resume => "Could not resume".into(),
            Self::Stop => "Could not stop recording".into(),
            Self::SetClock => "Could not set the clock".into(),
            Self::Usb(on) => format!(
                "Could not switch USB storage {}",
                if *on { "on" } else { "off" }
            ),
            Self::Download(recording) => format!("Could not download {}", recording.name()),
            Self::DownloadOverWifi => "Could not download over WiFi".into(),
            Self::Delete(recording) => format!("Could not delete {}", recording.name()),
        }
    }
}

/// Downloads what waits on the Pocket over WiFi, taking this Mac offline meanwhile.
pub fn download_over_wifi() {
    act(DeviceAction::DownloadOverWifi);
}

fn act(action: DeviceAction) {
    let (Some(running), Some(runtime)) = (AGENT.get(), RUNTIME.get()) else {
        return;
    };
    runtime.spawn(async move {
        if let Err(error) = perform(running, &action).await {
            tracing::warn!(?action, "{error:#}");
            notify(&action.failed(), &format!("{error:#}"), Click::Nothing);
        }
    });
}

async fn perform(running: &Running, action: &DeviceAction) -> Result<()> {
    let (handle, setup) = (&running.handle, &running.setup);
    let Credentials { address, key } = handle.credentials();
    match action {
        DeviceAction::Download(recording) => {
            let report = download_each(
                &handle.transport(),
                &address,
                &key,
                &setup.store,
                std::slice::from_ref(recording),
                &FetchOptions::default(),
                |_| {},
            )
            .await?;
            if let Some((_, error)) = report.failed.first() {
                bail!("{error}");
            }
            for saved in &report.saved {
                self::saved(
                    recording.name().as_str(),
                    &saved.path,
                    saved.sidecar.duration_s,
                    saved.sidecar.verified,
                );
            }
            post(Update::History(history::recent(
                setup.store.root(),
                HISTORY,
            )));
            handle.sync_now();
        }
        DeviceAction::DownloadOverWifi => {
            if setup.wifi_backend == BackendKind::Manual {
                bail!(
                    "wifi.backend is `manual` in the configuration; run `pocket \
                     wifi-transfer` in a terminal, which says when to switch"
                );
            }
            let host = Auto::new(
                setup.wifi_backend,
                RealSystem,
                setup.wifi_iface.clone(),
                |_| {},
            );
            let stop = STOP_WIFI.notified();
            handle
                .download_over_wifi(&running.transport, host, TcpDialer::default(), stop)
                .await?;
        }
        DeviceAction::Delete(recording) => {
            let report = delete_recordings(
                &handle.transport(),
                &address,
                &key,
                std::slice::from_ref(recording),
                &Timing::default(),
                |_, _| {},
            )
            .await?;
            if report.deleted() == 0 {
                bail!("the Pocket still lists it");
            }
            handle.sync_now();
        }
        _ => {
            let pocket = handle
                .pocket()
                .await
                .context("the Pocket is not connected")?;
            let result = match action {
                DeviceAction::Start => pocket.start_recording().await.map(drop),
                DeviceAction::Pause => pocket.pause_recording().await,
                DeviceAction::Resume => pocket.resume_recording().await,
                DeviceAction::Stop => pocket.stop_recording().await.map(drop),
                DeviceAction::SetClock => pocket.set_time(Timestamp::now()).await,
                DeviceAction::Usb(on) => pocket.set_usb(*on).await.map(drop),
                DeviceAction::Download(_)
                | DeviceAction::DownloadOverWifi
                | DeviceAction::Delete(_) => Ok(()),
            };
            pocket.close().await;
            result?;
            if matches!(action, DeviceAction::SetClock | DeviceAction::Usb(_)) {
                handle.refresh();
            }
        }
    }
    Ok(())
}

fn show_login_item(item: &CheckMenuItem, state: LoginItem) {
    let (text, clickable, checked) = menu::login_item(state);
    item.set_text(text);
    item.set_enabled(clickable);
    item.set_checked(checked);
}

fn clicked(id: &MenuId) {
    let handle = AGENT.get().map(|running| &running.handle);
    UI.with(|cell| {
        let cell = cell.borrow();
        let Some(ui) = cell.as_ref() else { return };
        let snapshot = &ui.snapshot;
        if id == ui.primary.id() {
            act(match snapshot.recording() {
                Some(recording) if recording.paused => DeviceAction::Resume,
                Some(_) => DeviceAction::Pause,
                None => DeviceAction::Start,
            });
        } else if id == ui.stop.id() {
            act(DeviceAction::Stop);
        } else if id == ui.sync_now.id() {
            if let Some(handle) = handle {
                handle.sync_now();
            }
        } else if id == ui.over_wifi.id() {
            download_over_wifi();
        } else if id == ui.set_clock.id() {
            act(DeviceAction::SetClock);
        } else if id == ui.usb.id() {
            act(DeviceAction::Usb(ui.usb.is_checked()));
        } else if id == ui.delete_after.id() {
            let on = ui.delete_after.is_checked();
            if let Some(handle) = handle {
                handle.set_delete_after(on);
            }
            save(|prefs| prefs.delete_after = on);
        } else if id == ui.open_at_login.id() {
            let wanted = !matches!(login::state(), LoginItem::On | LoginItem::NeedsApproval);
            show_login_item(&ui.open_at_login, login::set(wanted));
        } else if id == ui.connection.id() {
            match (handle, menu::link_action(&snapshot.status.link)) {
                (Some(handle), Some((_, LinkAction::Release))) => handle.release(),
                (Some(handle), Some((_, LinkAction::Reconnect))) => handle.reconnect(),
                _ => {}
            }
        } else if id == ui.open_folder.id() {
            if let Some(folder) = &ui.folder {
                open(folder, false);
            }
        } else if id == ui.quit.id() {
            if snapshot.connected() {
                save(|prefs| {
                    if let Some(device) = &mut prefs.device {
                        device.seen_at = Timestamp::now();
                    }
                });
            }
            quit();
        } else if let Some((_, path)) = ui.history_items.iter().find(|(item, _)| item.id() == id) {
            match (path.exists(), &ui.folder) {
                (true, _) => open(path, true),
                (false, Some(folder)) => open(folder, false),
                (false, None) => {}
            }
        } else if let Some(item) = ui.device_items.iter().find(|item| item.download.id() == id) {
            act(DeviceAction::Download(item.recording.clone()));
        } else if let Some(item) = ui.device_items.iter().find(|item| item.delete.id() == id) {
            confirm_delete(item.recording.clone(), item.downloaded, ui.tz.clone());
        }
    });
}

/// Quits, once this Mac is back on its own WiFi if a download took it off.
fn quit() {
    let Some(running) = AGENT.get() else {
        std::process::exit(0);
    };
    let exit = || {
        let _ = std::fs::remove_file(&running.setup.agent_socket);
        std::process::exit(0);
    };
    let mut status = running.handle.status();
    let over_wifi = status.borrow().work.is_over_wifi();
    match RUNTIME.get() {
        Some(runtime) if over_wifi => {
            STOP_WIFI.notify_one();
            runtime.spawn(async move {
                let restored = status.wait_for(|status| !status.work.is_over_wifi());
                let _ = tokio::time::timeout(WIFI_RESTORE, restored).await;
                exit();
            });
        }
        _ => exit(),
    }
}

/// Deletes `recording` from the Pocket once the user has said so.
///
/// The question runs its own event loop, so it is asked after the click is handled: the
/// menu could otherwise not be redrawn while it is open.
fn confirm_delete(recording: Recording, downloaded: bool, tz: TimeZone) {
    DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (question, cost) = menu::delete_question(&recording, downloaded, Timestamp::now(), &tz);
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(&question));
        alert.setInformativeText(&NSString::from_str(&cost));
        // The first button is the default, which Return presses.
        alert.addButtonWithTitle(&NSString::from_str("Keep"));
        alert
            .addButtonWithTitle(&NSString::from_str("Delete"))
            .setHasDestructiveAction(true);
        // A menu bar app is not active, and the question would open behind other windows.
        #[allow(deprecated, reason = "its replacement needs macOS 14")]
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        if alert.runModal() == NSAlertSecondButtonReturn {
            act(DeviceAction::Delete(recording));
        }
    });
}

/// Shows `path` in Finder.
pub fn reveal(path: &Path) {
    open(path, true);
}

/// Shows `path` in Finder (`reveal`) or opens it.
fn open(path: &Path, reveal: bool) {
    let mut command = Command::new("/usr/bin/open");
    if reveal {
        command.arg("-R");
    }
    if let Err(error) = command.arg(path).spawn() {
        tracing::warn!(%error, "could not open {}", path.display());
    }
}

/// One recording in "Recordings on the Pocket".
struct DeviceItem {
    menu: Submenu,
    download: MenuItem,
    delete: MenuItem,
    recording: Recording,
    downloaded: bool,
}

struct Ui {
    mtm: MainThreadMarker,
    tray: TrayIcon,
    menu: Menu,
    snapshot: Snapshot,
    face: Option<(Face, Ink)>,
    title: Option<String>,
    folder: Option<PathBuf>,
    tz: TimeZone,
    headline: MenuItem,
    recording_name: MenuItem,
    recording_live: MenuItem,
    recording_shown: bool,
    battery: MenuItem,
    details: MenuItem,
    seen: MenuItem,
    activity: MenuItem,
    primary: MenuItem,
    stop: MenuItem,
    history: Submenu,
    history_items: Vec<(MenuItem, PathBuf)>,
    on_device: Submenu,
    device_items: Vec<DeviceItem>,
    sync_now: MenuItem,
    over_wifi: MenuItem,
    set_clock: MenuItem,
    usb: CheckMenuItem,
    open_folder: MenuItem,
    delete_after: CheckMenuItem,
    open_at_login: CheckMenuItem,
    connection: MenuItem,
    quit: MenuItem,
}

impl Ui {
    fn new(
        mtm: MainThreadMarker,
        snapshot: Snapshot,
        folder: Option<PathBuf>,
        delete_after: bool,
    ) -> Result<Self> {
        let info = |text: &str| MenuItem::new(text, false, None);
        let headline = info("");
        let recording_name = info("");
        let recording_live = info("");
        let battery = info("");
        let details = info("");
        let seen = info("");
        let activity = info("");
        let primary = MenuItem::new("Start recording", false, None);
        let stop = MenuItem::new("Stop recording", false, None);
        let history = Submenu::new("Recent recordings", true);
        let on_device = Submenu::new("Recordings on the Pocket", false);
        let sync_now = MenuItem::new("Sync now", false, None);
        let over_wifi = MenuItem::new("Download over WiFi", false, None);
        let set_clock = MenuItem::new("Set the Pocket's clock now", false, None);
        let usb = CheckMenuItem::new("USB storage", false, false, None);
        let open_folder = MenuItem::new("Open recordings folder", folder.is_some(), None);
        let delete_after = CheckMenuItem::new(
            "Delete from the Pocket after download",
            folder.is_some(),
            delete_after,
            None,
        );
        let open_at_login = CheckMenuItem::new("Open at login", false, false, None);
        let connection = MenuItem::new("Disconnect", false, None);
        let quit = MenuItem::new("Quit Pocket Tray", true, None);
        let menu = Menu::new();
        let items: [&dyn IsMenuItem; 23] = [
            &headline,
            &battery,
            &details,
            &seen,
            &PredefinedMenuItem::separator(),
            &primary,
            &stop,
            &PredefinedMenuItem::separator(),
            &activity,
            &history,
            &on_device,
            &sync_now,
            &over_wifi,
            &PredefinedMenuItem::separator(),
            &set_clock,
            &usb,
            &delete_after,
            &PredefinedMenuItem::separator(),
            &open_folder,
            &connection,
            &PredefinedMenuItem::separator(),
            &open_at_login,
            &quit,
        ];
        menu.append_items(&items)
            .context("could not build the menu")?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_icon_templated(icon_for(menu::face(&snapshot), Ink::Dark)?)
            .build()
            .context("could not add the menu bar item")?;
        // The recording's time should not jiggle as its digits change.
        if let Some(button) = tray.ns_status_item().and_then(|item| item.button(mtm)) {
            let font =
                NSFont::monospacedDigitSystemFontOfSize_weight(NSFont::systemFontSize(), 0.0);
            button.setFont(Some(&font));
        }
        let mut ui = Self {
            mtm,
            tray,
            menu,
            snapshot: Snapshot::default(),
            face: None,
            title: None,
            folder,
            tz: TimeZone::system(),
            headline,
            recording_name,
            recording_live,
            recording_shown: false,
            battery,
            details,
            seen,
            activity,
            primary,
            stop,
            history,
            history_items: Vec::new(),
            on_device,
            device_items: Vec::new(),
            sync_now,
            over_wifi,
            set_clock,
            usb,
            open_folder,
            delete_after,
            open_at_login,
            connection,
            quit,
        };
        ui.snapshot = snapshot;
        ui.render();
        Ok(ui)
    }

    fn update(&mut self, update: Update) {
        match update {
            Update::Status(status) => self.snapshot.status = *status,
            Update::History(history) => self.snapshot.history = history,
            Update::Problem(problem) => self.snapshot.problem = problem,
        }
        self.render();
    }

    /// The menu bar's appearance, which a coloured icon's card must suit.
    fn ink(&self) -> Ink {
        let Some(button) = self
            .tray
            .ns_status_item()
            .and_then(|item| item.button(self.mtm))
        else {
            return Ink::Dark;
        };
        // The names' values are their own names, as AppKit defines them.
        let names = NSArray::from_retained_slice(&[
            NSString::from_str("NSAppearanceNameAqua"),
            NSString::from_str(DARK_AQUA),
        ]);
        let best = button
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&names);
        if best.is_some_and(|name| name.to_string() == DARK_AQUA) {
            Ink::Light
        } else {
            Ink::Dark
        }
    }

    fn render(&mut self) {
        let now = Timestamp::now();
        let snapshot = self.snapshot.clone();
        let face = menu::face(&snapshot);
        let ink = if face.is_template() {
            Ink::Dark
        } else {
            self.ink()
        };
        if self.face != Some((face, ink)) {
            let drawn = icon_for(face, ink).and_then(|icon| {
                if face.is_template() {
                    self.tray.set_icon_templated(Some(icon))?;
                } else {
                    self.tray.set_icon(Some(icon))?;
                }
                Ok(())
            });
            match drawn {
                Ok(()) => self.face = Some((face, ink)),
                Err(error) => tracing::warn!("could not update the icon: {error:#}"),
            }
        }
        let title = menu::title(&snapshot, now);
        if title != self.title {
            self.tray.set_title(title.as_deref());
            self.title = title;
        }
        let _ = self.tray.set_tooltip(Some(menu::tooltip(&snapshot, now)));

        self.headline.set_text(menu::headline(&snapshot, now));
        self.render_recording(&snapshot);
        let device = snapshot.device();
        self.battery
            .set_text(device.map_or_else(|| "Battery unknown".into(), menu::battery_and_storage));
        self.details
            .set_text(device.and_then(menu::details).unwrap_or_default());
        self.seen.set_text(menu::seen(&snapshot, now));
        self.activity.set_text(menu::activity(&snapshot, now));

        let enabled = menu::enabled(&snapshot);
        let (primary, primary_on) = match snapshot.recording() {
            Some(recording) if recording.paused => ("Resume recording", enabled.resume),
            Some(_) => ("Pause recording", enabled.pause),
            None => ("Start recording", enabled.start),
        };
        self.primary.set_text(primary);
        self.primary.set_enabled(primary_on);
        self.stop.set_enabled(enabled.stop);
        self.sync_now
            .set_enabled(enabled.sync && self.folder.is_some());
        let (over_wifi, over_wifi_on) = menu::wifi_item(&snapshot.status);
        self.over_wifi.set_text(over_wifi);
        self.over_wifi
            .set_enabled(over_wifi_on && self.folder.is_some());
        self.set_clock.set_enabled(enabled.clock);
        self.usb.set_enabled(enabled.usb);
        self.usb.set_checked(menu::usb_on(&snapshot));
        if AGENT.get().is_some() {
            self.delete_after.set_checked(snapshot.status.delete_after);
        }
        show_login_item(&self.open_at_login, login::state());
        let link_action = menu::link_action(&snapshot.status.link);
        self.connection
            .set_text(link_action.map_or("Reconnect", |(text, _)| text));
        self.connection.set_enabled(
            link_action.is_some()
                && AGENT.get().is_some()
                && snapshot.problem.is_none()
                && !snapshot.status.work.is_over_wifi(),
        );
        self.render_history(&snapshot.history, now);
        self.render_on_device(&snapshot, enabled.on_device, now);
    }

    /// Shows the recording's lines under the headline while there is one.
    fn render_recording(&mut self, snapshot: &Snapshot) {
        match menu::recording_lines(snapshot) {
            Some((name, live)) => {
                self.recording_name.set_text(name);
                self.recording_live.set_text(live);
                if !self.recording_shown {
                    let _ = self.menu.insert(&self.recording_name, 1);
                    let _ = self.menu.insert(&self.recording_live, 2);
                    self.recording_shown = true;
                }
            }
            None if self.recording_shown => {
                let _ = self.menu.remove(&self.recording_name);
                let _ = self.menu.remove(&self.recording_live);
                self.recording_shown = false;
            }
            None => {}
        }
    }

    fn render_history(&mut self, entries: &[Entry], now: Timestamp) {
        let paths: Vec<&PathBuf> = entries.iter().map(|e| &e.path).collect();
        let shown: Vec<&PathBuf> = self.history_items.iter().map(|(_, p)| p).collect();
        let lines: Vec<String> = entries
            .iter()
            .map(|e| menu::history_line(e, now, &self.tz))
            .collect();
        if paths == shown && !self.history.items().is_empty() {
            for ((item, _), line) in self.history_items.iter().zip(&lines) {
                item.set_text(line);
            }
            return;
        }
        self.history_items.clear();
        while self.history.remove_at(0).is_some() {}
        if entries.is_empty() {
            let _ = self.history.append(&MenuItem::new("None yet", false, None));
            return;
        }
        for (entry, line) in entries.iter().zip(lines) {
            let item = MenuItem::new(line, true, None);
            let _ = self.history.append(&item);
            self.history_items.push((item, entry.path.clone()));
        }
    }

    fn render_on_device(&mut self, snapshot: &Snapshot, enabled: bool, now: Timestamp) {
        self.on_device.set_enabled(enabled);
        let listed = snapshot.status.on_device.as_deref().unwrap_or_default();
        let unchanged = listed.len() == self.device_items.len()
            && listed.iter().zip(&self.device_items).all(|(listed, item)| {
                listed.recording.id == item.recording.id && listed.downloaded == item.downloaded
            });
        if unchanged && !self.on_device.items().is_empty() {
            for (listed, item) in listed.iter().zip(&self.device_items) {
                item.menu
                    .set_text(menu::on_device_line(listed, now, &self.tz));
            }
            return;
        }
        self.device_items.clear();
        while self.on_device.remove_at(0).is_some() {}
        if listed.is_empty() {
            let _ = self.on_device.append(&MenuItem::new("None", false, None));
            return;
        }
        for listed in listed.iter().rev() {
            let menu = Submenu::new(menu::on_device_line(listed, now, &self.tz), true);
            let download = MenuItem::new(
                if listed.downloaded {
                    "Download again"
                } else {
                    "Download"
                },
                true,
                None,
            );
            let delete = MenuItem::new("Delete from the Pocket", true, None);
            let _ = menu.append_items(&[&download, &delete]);
            let _ = self.on_device.append(&menu);
            self.device_items.push(DeviceItem {
                menu,
                download,
                delete,
                recording: listed.recording.clone(),
                downloaded: listed.downloaded,
            });
        }
        self.device_items.reverse();
    }
}

fn icon_for(face: Face, ink: Ink) -> Result<Icon> {
    Icon::from_rgba_with_scale(icon::render(face, ink), icon::WIDTH, icon::HEIGHT, 2.0)
        .context("could not draw the icon")
}
