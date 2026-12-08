use std::path::Path;

use super::*;
use crate::sim::{SimLink, SimulatedPocket};
use crate::store::Layout;

struct Running {
    handle: AgentHandle<SimLink>,
    status: watch::Receiver<AgentStatus>,
    events: broadcast::Receiver<AgentEvent>,
    dir: tempfile::TempDir,
}

impl Running {
    fn output(&self) -> std::path::PathBuf {
        self.dir.path().join("rec")
    }

    fn live(&self) -> std::path::PathBuf {
        self.dir.path().join("live")
    }

    async fn until(&mut self, what: &str, done: impl Fn(&AgentStatus) -> bool) -> AgentStatus {
        tokio::time::timeout(Duration::from_secs(600), async {
            loop {
                {
                    let status = self.status.borrow_and_update();
                    if done(&status) {
                        return status.clone();
                    }
                }
                self.status.changed().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never {what}: {:#?}", *self.status.borrow()))
    }

    async fn event(&mut self, pick: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        tokio::time::timeout(Duration::from_secs(600), async {
            loop {
                let event = self.events.recv().await.unwrap();
                if pick(&event) {
                    return event;
                }
            }
        })
        .await
        .expect("the event in time")
    }

    async fn synced(&mut self) -> AgentStatus {
        self.until("synced", |s| s.last_sync.is_some() && s.work == Work::Idle)
            .await
    }
}

fn start(sim: &SimulatedPocket, change: impl FnOnce(&mut AgentConfig)) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("rec")).with_layout(Layout::Flat);
    let mut config = AgentConfig::new(
        SimulatedPocket::ADDRESS,
        SimulatedPocket::KEY.parse().unwrap(),
        store,
        dir.path().join("live"),
    );
    config.fetch.retry_delay = Duration::from_millis(100);
    config.cleanup.list_retry_pause = Duration::from_millis(100);
    change(&mut config);
    let (agent, handle) = Agent::new(sim.clone(), config);
    let status = handle.status();
    let events = handle.events();
    tokio::spawn(agent.run());
    Running {
        handle,
        status,
        events,
        dir,
    }
}

fn connected(status: &AgentStatus) -> bool {
    matches!(status.link, LinkStatus::Connected { .. })
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn it_looks_again_quickly_then_less_often() {
    let retry = Retry::default();
    let secs = Duration::from_secs;
    assert_eq!(retry.delay(secs(0), false), secs(5));
    assert_eq!(retry.delay(secs(59), false), secs(5));
    assert_eq!(retry.delay(secs(60), false), secs(30));
    assert_eq!(retry.delay(secs(599), false), secs(30));
    assert_eq!(retry.delay(secs(600), false), secs(120));
    assert_eq!(
        retry.delay(secs(3600), true),
        secs(5),
        "a recording was under way"
    );
}

#[tokio::test(start_paused = true)]
async fn it_connects_reports_the_device_and_downloads_what_is_new() {
    let sim =
        SimulatedPocket::new()
            .with_battery(64)
            .with_recording("2026-12-01", "20261201093000", 3);
    let mut agent = start(&sim, |_| {});
    let status = agent.synced().await;
    assert!(connected(&status), "{status:#?}");
    let device = status.device.unwrap();
    assert_eq!(device.battery, Some(64));
    assert_eq!(device.firmware.as_deref(), Some("1.8.9"));
    assert_eq!(device.usb, Some(false));
    assert_eq!(device.mode, Some(Mode::Conversation));
    assert_eq!(device.state, Some(DeviceState::Idle));
    assert_eq!(device.free_mb, Some(60_846));
    let summary = status.last_sync.unwrap();
    assert_eq!((summary.saved, summary.failed, summary.deleted), (1, 0, 0));
    assert_eq!(
        files(&agent.output()),
        ["20261201093000.mp3", "20261201093000.mp3.json"]
    );
    let on_device = status.on_device.unwrap();
    assert_eq!(on_device.len(), 1);
    assert!(on_device[0].downloaded);
    assert!(sim.is_connected(), "it stays connected");
}

#[tokio::test(start_paused = true)]
async fn a_recording_made_on_the_device_is_copied_live_then_downloaded() {
    let sim = SimulatedPocket::new();
    sim.set_clock(Timestamp::now());
    let mut agent = start(&sim, |_| {});
    agent.synced().await;

    sim.press_record();
    let status = agent.until("recording", |s| s.recording.is_some()).await;
    let recording = status.recording.unwrap();
    let live_path = recording.live_path.clone().unwrap();
    assert_eq!(
        live_path,
        agent.live().join(format!("{}.mp3", recording.name))
    );
    assert!(!recording.partial);

    tokio::time::sleep(Duration::from_secs(3)).await;
    sim.press_pause();
    agent
        .until("paused", |s| s.recording.as_ref().is_some_and(|r| r.paused))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (_, recorded) = sim.current_recording().unwrap();
    assert_eq!(
        std::fs::read(&live_path).unwrap(),
        recorded,
        "the live copy is what was recorded"
    );
    sim.press_pause();
    tokio::time::sleep(Duration::from_secs(1)).await;
    sim.press_record();

    let AgentEvent::Saved {
        name,
        path,
        verified,
        ..
    } = agent.event(|e| matches!(e, AgentEvent::Saved { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(name, recording.name);
    assert!(verified);
    let date = name.parse::<RecordingName>().unwrap().date().unwrap();
    assert_eq!(
        std::fs::read(path).unwrap(),
        sim.recording(date.as_str(), &name).unwrap()
    );
    let status = agent.synced().await;
    assert!(status.recording.is_none());
    assert!(!live_path.exists(), "the verified download replaced it");
    assert!(
        !sim.commands().iter().any(|c| c.starts_with("APP&T&")),
        "a clock that is right is left alone"
    );
}

#[tokio::test(start_paused = true)]
async fn delete_after_clears_what_was_saved() {
    let sim = SimulatedPocket::new()
        .with_recording("2026-12-01", "20261201093000", 2)
        .with_recording("2026-12-02", "PH261202080000", 2);
    let mut agent = start(&sim, |c| c.delete_after = true);
    let status = agent.synced().await;
    assert_eq!(status.last_sync.unwrap().deleted, 2);
    assert_eq!(sim.recording_ids(), Vec::<String>::new());
    assert_eq!(status.on_device, Some(Vec::new()));
}

#[tokio::test(start_paused = true)]
async fn a_link_lost_mid_recording_is_rejoined_and_the_copy_continued() {
    let sim = SimulatedPocket::new();
    sim.set_clock(Timestamp::now());
    let mut agent = start(&sim, |_| {});
    agent.synced().await;
    sim.press_record();
    let status = agent.until("recording", |s| s.recording.is_some()).await;
    let live_path = status.recording.unwrap().live_path.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    sim.drop_link();
    agent.until("gone", |s| !connected(s)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let rejoined = agent
        .until("back", |s| {
            connected(s) && s.recording.as_ref().is_some_and(|r| r.elapsed_s >= 3)
        })
        .await
        .recording
        .unwrap();
    assert!(rejoined.partial);
    assert_eq!(rejoined.live_path.as_ref(), Some(&live_path));
    let before = std::fs::metadata(&live_path).unwrap().len();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        std::fs::metadata(&live_path).unwrap().len() > before,
        "continued"
    );

    sim.press_record();
    agent
        .event(|e| matches!(e, AgentEvent::Saved { verified: true, .. }))
        .await;
    assert!(!live_path.exists());
}

#[tokio::test(start_paused = true)]
async fn clients_share_the_connection_with_the_key_checked_by_the_agent() {
    let sim = SimulatedPocket::new();
    let mut agent = start(&sim, |_| {});
    agent.synced().await;

    let pocket = agent.handle.pocket().await.unwrap();
    assert_eq!(pocket.battery().await.unwrap(), 80);
    let started = pocket.start_recording().await.unwrap();
    pocket.close().await;
    assert!(
        sim.is_connected(),
        "a client leaving does not end the agent's link"
    );
    agent.until("recording", |s| s.recording.is_some()).await;

    let late = agent.handle.pocket().await.unwrap();
    let mut events = late.events_since(Mark::START);
    let Some(DeviceEvent::RecordingInProgress { name, .. }) = events.next().await else {
        panic!("a late client is told of the recording, as the device would");
    };
    assert_eq!(name, started.name);
    late.stop_recording().await.unwrap();
    late.close().await;

    let wrong: SessionKey = "WRONGKEY00000000".parse().unwrap();
    let connection = Connection::open(&agent.handle.transport(), SimulatedPocket::ADDRESS)
        .await
        .unwrap();
    assert!(matches!(
        connection.authenticate(&wrong).await,
        Err(Error::KeyRejected)
    ));
    assert!(sim.is_connected());
    assert_eq!(
        sim.commands()
            .iter()
            .filter(|c| c.starts_with("APP&SK&"))
            .count(),
        1,
        "only the agent's own key reaches the device"
    );
}

#[tokio::test(start_paused = true)]
async fn a_change_made_through_it_shows_once_refreshed() {
    let sim = SimulatedPocket::new();
    let mut agent = start(&sim, |_| {});
    agent.synced().await;
    let pocket = agent.handle.pocket().await.unwrap();
    pocket.set_usb(true).await.unwrap();
    pocket.close().await;
    agent.handle.refresh();
    let status = agent
        .until("USB on", |s| {
            s.device.as_ref().and_then(|d| d.usb) == Some(true)
        })
        .await;
    assert!(connected(&status));
}

#[tokio::test(start_paused = true)]
async fn it_lets_go_when_asked_and_comes_back() {
    let sim = SimulatedPocket::new();
    let mut agent = start(&sim, |_| {});
    agent.synced().await;
    agent.handle.release();
    agent
        .until("released", |s| s.link == LinkStatus::Released)
        .await;
    assert!(!sim.is_connected());
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(!sim.is_connected(), "it stays away");
    agent.handle.reconnect();
    agent.until("back", connected).await;

    let lease = agent.handle.lease();
    agent
        .until("leased", |s| s.link == LinkStatus::Released)
        .await;
    let direct = Pocket::connect(
        &sim,
        SimulatedPocket::ADDRESS,
        &SimulatedPocket::KEY.parse().unwrap(),
    )
    .await
    .unwrap();
    direct.close().await;
    drop(lease);
    agent.until("back after the lease", connected).await;
}

#[tokio::test(start_paused = true)]
async fn the_clock_is_set_when_a_new_recording_is_named_off() {
    let sim = SimulatedPocket::new();
    sim.set_clock("2026-01-01T00:00:00Z".parse().unwrap());
    let mut agent = start(&sim, |_| {});
    agent.synced().await;
    sim.press_record();
    agent.until("recording", |s| s.recording.is_some()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(sim.commands().iter().any(|c| c.starts_with("APP&T&")));
}

#[tokio::test(start_paused = true)]
async fn a_low_battery_is_told_once_per_level() {
    let sim = SimulatedPocket::new().with_battery(14);
    let mut agent = start(&sim, |c| c.heartbeat = Duration::from_secs(1));
    assert_eq!(
        agent
            .event(|e| matches!(e, AgentEvent::LowBattery(_)))
            .await,
        AgentEvent::LowBattery(14)
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
    while let Ok(event) = agent.events.try_recv() {
        assert!(!matches!(event, AgentEvent::LowBattery(_)), "told again");
    }
}

#[tokio::test(start_paused = true)]
async fn an_absent_device_is_looked_for_until_it_comes() {
    let sim = SimulatedPocket::new().with_recording("2026-12-01", "20261201093000", 1);
    sim.set_advertising(false);
    let mut agent = start(&sim, |_| {});
    let status = agent
        .until("searching", |s| {
            matches!(s.link, LinkStatus::Searching { .. })
        })
        .await;
    assert!(status.device.is_none());
    tokio::time::sleep(Duration::from_secs(300)).await;
    sim.set_advertising(true);
    agent.synced().await;
}

#[tokio::test(start_paused = true)]
async fn it_holds_the_device_lock_only_while_it_works_the_device() {
    let sim = SimulatedPocket::new();
    let lock_dir = tempfile::tempdir().unwrap();
    let lock_path = lock_dir.path().join("device.lock");
    let held = crate::lock::DeviceLock::acquire(&lock_path, "pid 7 (download-all)").unwrap();
    let path = lock_path.clone();
    let mut agent = start(&sim, |c| c.lock_path = Some(path));
    let status = agent
        .until("busy", |s| matches!(s.link, LinkStatus::Busy { .. }))
        .await;
    assert_eq!(
        status.link,
        LinkStatus::Busy {
            holder: "pid 7 (download-all)".into()
        }
    );
    drop(held);
    agent.until("connected", connected).await;
    assert!(matches!(
        crate::lock::DeviceLock::acquire(&lock_path, "me"),
        Err(Error::Locked { .. })
    ));
    let lease = agent.handle.lease();
    agent
        .until("leased", |s| s.link == LinkStatus::Released)
        .await;
    let mine = crate::lock::DeviceLock::acquire(&lock_path, "me").unwrap();
    drop(mine);
    drop(lease);
    agent.until("back", connected).await;
}
