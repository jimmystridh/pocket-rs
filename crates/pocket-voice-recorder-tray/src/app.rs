//! The menu bar item, on the main thread, fed by a worker thread that checks the device.
//!
//! The worker owns the Bluetooth transport and a tokio runtime; each change it reports is
//! posted to the main queue, where the menu and icon are redrawn. Menu clicks arrive on
//! the main thread too.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use dispatch2::DispatchQueue;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use pocket_voice_recorder::ble::BleTransport;
use pocket_voice_recorder_cli::{Configured, Vars, configured};
use tokio::sync::Notify;
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::history::Entry;
use crate::icon::{self, Face};
use crate::menu;
use crate::prefs::Prefs;
use crate::worker::{self, Device, Options, Outcome, Snapshot};

/// The wait between checks, unless `POCKET_TRAY_INTERVAL` (minutes) says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_mins(15);
/// How often the menu's "N min ago" is brought up to date between checks.
const REFRESH: Duration = Duration::from_secs(60);

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// What the worker and the menu share.
struct Shared {
    trigger: Notify,
    delete_after: AtomicBool,
    prefs: Mutex<(PathBuf, Prefs)>,
}

impl Shared {
    fn save(&self, change: impl FnOnce(&mut Prefs)) {
        let Ok(mut guard) = self.prefs.lock() else {
            return;
        };
        let (path, prefs) = &mut *guard;
        change(prefs);
        if let Err(error) = prefs.save(path) {
            tracing::warn!(%error, "could not save {}", path.display());
        }
    }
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
    let shared = Arc::new(Shared {
        trigger: Notify::new(),
        delete_after: AtomicBool::new(prefs.delete_after),
        prefs: Mutex::new((prefs_path, prefs.clone())),
    });
    let mut snapshot = Snapshot {
        device: prefs.device.clone(),
        ..Snapshot::default()
    };
    let folder = setup.as_ref().ok().map(|s| s.store.root().to_owned());
    if let Some(root) = &folder {
        snapshot.history = crate::history::recent(root, worker::HISTORY);
    }
    if let Err(error) = &setup {
        snapshot.outcome = Some(Outcome::Failed(format!("{error:#}")));
    }

    // The status item can only be made once the app is running.
    let ui_shared = Arc::clone(&shared);
    DispatchQueue::main().exec_async(move || {
        let ui = match Ui::new(&snapshot, folder, prefs.delete_after) {
            Ok(ui) => ui,
            Err(error) => {
                tracing::error!("{error:#}");
                std::process::exit(1);
            }
        };
        UI.with(|cell| *cell.borrow_mut() = Some(ui));
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            clicked(&event.id, &ui_shared);
        })));
    });

    if let Ok(setup) = setup {
        let interval = vars
            .get("POCKET_TRAY_INTERVAL")
            .and_then(|m| m.parse::<f64>().ok())
            .filter(|m| m.is_finite() && *m > 0.0)
            .map_or(DEFAULT_INTERVAL, |m| Duration::from_secs_f64(m * 60.0));
        let worker_shared = Arc::clone(&shared);
        let started = std::thread::Builder::new()
            .name("pocket-worker".into())
            .spawn(move || work(&setup, interval, &worker_shared, prefs.device));
        if let Err(error) = started {
            tracing::error!(%error, "could not start the worker");
            return ExitCode::FAILURE;
        }
    }

    app.run();
    ExitCode::SUCCESS
}

/// The worker thread: check, wait for the interval or a click on "Sync now", repeat.
fn work(
    setup: &Configured,
    interval: Duration,
    shared: &Shared,
    device: Option<worker::DeviceInfo>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "could not start the async runtime");
            return;
        }
    };
    let device_setup = Device {
        address: setup.address.clone(),
        key: setup.key.clone(),
        store: setup.store.clone(),
        lock_path: Some(setup.lock_path.clone()),
    };
    runtime.block_on(async {
        let mut snapshot = Snapshot {
            device,
            history: crate::history::recent(setup.store.root(), worker::HISTORY),
            ..Snapshot::default()
        };
        let mut transport = None;
        loop {
            if transport.is_none() {
                match BleTransport::new().await {
                    Ok(made) => transport = Some(made),
                    Err(error) => {
                        snapshot.outcome = Some(Outcome::Failed(format!("Bluetooth: {error}")));
                        snapshot.checked_at = Some(Timestamp::now());
                        post(&snapshot);
                    }
                }
            }
            if let Some(transport) = &transport {
                let options = Options {
                    delete_after: shared.delete_after.load(Ordering::Relaxed),
                    ..Options::default()
                };
                worker::check(transport, &device_setup, &options, &mut snapshot, &mut post).await;
                let seen = snapshot.device.clone();
                shared.save(|prefs| prefs.device = seen);
            }
            wait(interval, shared, &snapshot).await;
        }
    });
}

/// Waits `interval`, or less if "Sync now" is clicked, redrawing every [`REFRESH`].
async fn wait(interval: Duration, shared: &Shared, snapshot: &Snapshot) {
    let deadline = tokio::time::Instant::now() + interval;
    loop {
        let next = (tokio::time::Instant::now() + REFRESH).min(deadline);
        tokio::select! {
            () = shared.trigger.notified() => return,
            () = tokio::time::sleep_until(next) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        post(snapshot);
    }
}

/// Redraws the menu with `snapshot`, on the main thread.
fn post(snapshot: &Snapshot) {
    let snapshot = snapshot.clone();
    DispatchQueue::main().exec_async(move || {
        UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.render(&snapshot);
            }
        });
    });
}

fn clicked(id: &MenuId, shared: &Shared) {
    UI.with(|cell| {
        let cell = cell.borrow();
        let Some(ui) = cell.as_ref() else { return };
        if id == ui.sync_now.id() {
            shared.trigger.notify_one();
        } else if id == ui.delete_after.id() {
            let on = ui.delete_after.is_checked();
            shared.delete_after.store(on, Ordering::Relaxed);
            shared.save(|prefs| prefs.delete_after = on);
        } else if id == ui.open_folder.id() {
            if let Some(folder) = &ui.folder {
                open(folder, false);
            }
        } else if id == ui.quit.id() {
            std::process::exit(0);
        } else if let Some((_, path)) = ui.history_items.iter().find(|(item, _)| item.id() == id) {
            match (path.exists(), &ui.folder) {
                (true, _) => open(path, true),
                (false, Some(folder)) => open(folder, false),
                (false, None) => {}
            }
        }
    });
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

struct Ui {
    tray: TrayIcon,
    face: Face,
    folder: Option<PathBuf>,
    tz: TimeZone,
    headline: MenuItem,
    storage: MenuItem,
    details: MenuItem,
    seen: MenuItem,
    status: MenuItem,
    history: Submenu,
    history_items: Vec<(MenuItem, PathBuf)>,
    sync_now: MenuItem,
    open_folder: MenuItem,
    delete_after: CheckMenuItem,
    quit: MenuItem,
}

impl Ui {
    fn new(snapshot: &Snapshot, folder: Option<PathBuf>, delete_after: bool) -> Result<Self> {
        let info = |text: &str| MenuItem::new(text, false, None);
        let headline = info("");
        let storage = info("");
        let details = info("");
        let seen = info("");
        let status = info("");
        let history = Submenu::new("Recent recordings", true);
        let sync_now = MenuItem::new("Sync now", folder.is_some(), None);
        let open_folder = MenuItem::new("Open recordings folder", folder.is_some(), None);
        let delete_after = CheckMenuItem::new(
            "Delete from the Pocket after download",
            folder.is_some(),
            delete_after,
            None,
        );
        let quit = MenuItem::new("Quit Pocket Tray", true, None);
        let menu = Menu::new();
        let items: [&dyn IsMenuItem; 13] = [
            &headline,
            &storage,
            &details,
            &seen,
            &PredefinedMenuItem::separator(),
            &status,
            &history,
            &PredefinedMenuItem::separator(),
            &sync_now,
            &open_folder,
            &delete_after,
            &PredefinedMenuItem::separator(),
            &quit,
        ];
        menu.append_items(&items)
            .context("could not build the menu")?;
        let face = menu::face(snapshot);
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon_templated(icon_for(face)?)
            .with_tooltip(menu::tooltip(snapshot, Timestamp::now()))
            .build()
            .context("could not add the menu bar item")?;
        let mut ui = Self {
            tray,
            face,
            folder,
            tz: TimeZone::system(),
            headline,
            storage,
            details,
            seen,
            status,
            history,
            history_items: Vec::new(),
            sync_now,
            open_folder,
            delete_after,
            quit,
        };
        ui.render(snapshot);
        Ok(ui)
    }

    fn render(&mut self, snapshot: &Snapshot) {
        let now = Timestamp::now();
        let face = menu::face(snapshot);
        if face != self.face {
            match icon_for(face).and_then(|icon| Ok(self.tray.set_icon_templated(Some(icon))?)) {
                Ok(()) => self.face = face,
                Err(error) => tracing::warn!("could not update the icon: {error:#}"),
            }
        }
        let _ = self.tray.set_tooltip(Some(menu::tooltip(snapshot, now)));
        self.headline.set_text(menu::headline(snapshot));
        let device = snapshot.device.as_ref();
        self.storage.set_text(
            device
                .and_then(menu::storage)
                .unwrap_or_else(|| "Free space: unknown".into()),
        );
        self.details
            .set_text(device.and_then(menu::details).unwrap_or_default());
        self.seen
            .set_text(device.map_or_else(|| "Never seen".into(), |info| menu::seen(info, now)));
        self.status.set_text(menu::status(snapshot, now));
        self.sync_now
            .set_enabled(self.folder.is_some() && snapshot.activity == worker::Activity::Idle);
        self.render_history(&snapshot.history, now);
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
        for (item, _) in self.history_items.drain(..) {
            let _ = self.history.remove(&item);
        }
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
}

fn icon_for(face: Face) -> Result<Icon> {
    Icon::from_rgba_with_scale(icon::render(face), icon::WIDTH, icon::HEIGHT, 2.0)
        .context("could not draw the icon")
}
