use std::sync::{Arc, Mutex};

use super::*;
use crate::sim::{SimDialer, SimHostWifi, SimLink, SimulatedPocket, WifiReset, mp3_audio};
use crate::store::Sidecar;
use crate::types::{RecordingId, SessionKey};

const DATE: &str = "2026-12-01";

type Events = Arc<Mutex<Vec<WifiEvent>>>;

fn key() -> SessionKey {
    SimulatedPocket::KEY.parse().unwrap()
}

fn rec(name: &str, seconds: u32) -> Recording {
    Recording::new(RecordingId::parse(DATE, name).unwrap(), seconds)
}

fn names(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("PH2612010{i}0000")).collect()
}

fn device(firmware: &str, count: usize) -> SimulatedPocket {
    let sim = SimulatedPocket::new().with_firmware(firmware);
    for name in names(count) {
        sim.add_recording(DATE, &name, mp3_audio(20));
    }
    sim
}

async fn pocket(sim: &SimulatedPocket) -> Pocket<SimLink> {
    Pocket::connect(sim, SimulatedPocket::ADDRESS, &key())
        .await
        .unwrap()
}

fn options(firmware: &str) -> WifiOptions {
    WifiOptions::for_firmware(&Firmware::new(firmware))
}

/// What a test watches besides the session.
struct Rig {
    events: Events,
    host: SimHostWifi,
    dialer: SimDialer,
}

async fn start<'p>(
    pocket: &'p Pocket<SimLink>,
    sim: &SimulatedPocket,
    options: WifiOptions,
) -> (
    Result<WifiSession<'p, SimLink, SimHostWifi, SimDialer>>,
    Rig,
) {
    let rig = Rig {
        events: Arc::default(),
        host: sim.host_wifi(),
        dialer: sim.dialer(),
    };
    let session = WifiSession::start(pocket, rig.host.clone(), rig.dialer.clone(), options, {
        let events = Arc::clone(&rig.events);
        move |e| events.lock().unwrap().push(e)
    })
    .await;
    (session, rig)
}

fn count(events: &Events, wanted: impl Fn(&WifiEvent) -> bool) -> usize {
    events.lock().unwrap().iter().filter(|e| wanted(e)).count()
}

#[tokio::test(start_paused = true)]
async fn three_files_restart_the_access_point_after_two() {
    let sim = device("1.8.9", 3);
    let pocket = pocket(&sim).await;
    let (session, Rig { events, host, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    assert_eq!(session.ssid(), Some("PKT01_GREY_SIM00001"));
    for name in names(3) {
        let transfer = session.download(&rec(&name, 20)).await.unwrap();
        assert_eq!(transfer.data, mp3_audio(20));
        assert!(transfer.marker_ok);
    }
    assert_eq!(session.ap_starts(), 2);
    session.close().await.unwrap();
    assert_eq!(count(&events, |e| *e == WifiEvent::Restarting), 1);
    assert_eq!(
        host.calls(),
        [
            "setup",
            "prepare PKT01_GREY_SIM00001 SIMKEY01",
            "join",
            "leave",
            "join",
            "restore"
        ]
    );
    assert_eq!(sim.wifi_status(), crate::protocol::WifiStatus::Off);
}

#[tokio::test(start_paused = true)]
async fn the_switch_follows_the_file_request_on_an_open_connection() {
    let sim = device("1.8.9", 1);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    session.download(&rec(&names(1)[0], 20)).await.unwrap();
    session.close().await.unwrap();
    let commands = sim.commands();
    let request = commands
        .iter()
        .position(|c| *c == format!("APP&U&{DATE}&{}", names(1)[0]))
        .unwrap();
    assert_eq!(commands[request + 1], "APP&U&WIFI");
}

#[tokio::test(start_paused = true)]
async fn a_failure_still_lowers_the_access_point_and_restores_wifi() {
    let sim = device("1.8.9", 1);
    let pocket = pocket(&sim).await;
    let (session, Rig { host, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let reset = WifiReset {
        after_bytes: 1000,
        abort: true,
    };
    sim.faults(|f| f.wifi_resets.extend([reset, reset]));
    assert!(session.download(&rec(&names(1)[0], 20)).await.is_err());
    session.close().await.unwrap();
    assert_eq!(host.calls().last().unwrap(), "restore");
    assert!(sim.commands().iter().any(|c| c == "APP&WIFIC"));
    assert_eq!(sim.wifi_status(), crate::protocol::WifiStatus::Off);
}

#[tokio::test(start_paused = true)]
async fn a_missing_marker_keeps_the_file() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| f.missing_end_markers = 1);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let transfer = session.download(&rec(&names(1)[0], 20)).await.unwrap();
    assert_eq!(transfer.data, mp3_audio(20));
    assert!(!transfer.marker_ok);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_refused_connection_restarts_the_access_point_for_the_next_file() {
    let sim = device("1.8.9", 4);
    let pocket = pocket(&sim).await;
    // Ask for one more connection than the device serves on 1.8.
    let options = WifiOptions {
        files_per_session: 3,
        connect_wait: Duration::from_secs(4),
        ..options("1.8.9")
    };
    let (session, _rig) = start(&pocket, &sim, options).await;
    let mut session = session.unwrap();
    let names = names(4);
    session.download(&rec(&names[0], 20)).await.unwrap();
    session.download(&rec(&names[1], 20)).await.unwrap();
    let error = session.download(&rec(&names[2], 20)).await.unwrap_err();
    assert!(
        matches!(error, Error::Wifi(WifiError::Connect(_))),
        "{error}"
    );
    session.download(&rec(&names[3], 20)).await.unwrap();
    assert_eq!(session.ap_starts(), 2);
    session.close().await.unwrap();
    assert!(
        !sim.commands()
            .iter()
            .any(|c| c == &format!("APP&U&{DATE}&{}", names[2])),
        "never request a file without a connection open"
    );
}

#[tokio::test(start_paused = true)]
async fn firmware_1_7_restarts_the_access_point_for_every_file() {
    let sim = device("1.7.4", 3);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.7.4")).await;
    let mut session = session.unwrap();
    for name in names(3) {
        session.download(&rec(&name, 20)).await.unwrap();
    }
    assert_eq!(session.ap_starts(), 3);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_reset_before_any_data_retries_the_file_on_a_fresh_access_point() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| {
        f.wifi_resets.push_back(WifiReset {
            after_bytes: 0,
            abort: true,
        });
    });
    let pocket = pocket(&sim).await;
    let (session, Rig { events, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let transfer = session.download(&rec(&names(1)[0], 20)).await.unwrap();
    assert_eq!(transfer.data, mp3_audio(20));
    assert_eq!(session.ap_starts(), 2);
    assert_eq!(
        count(&events, |e| matches!(e, WifiEvent::Retrying { .. })),
        1
    );
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_close_before_any_data_retries_the_file() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| {
        f.wifi_resets.push_back(WifiReset {
            after_bytes: 0,
            abort: false,
        });
    });
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    assert!(session.download(&rec(&names(1)[0], 20)).await.is_ok());
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_reset_mid_file_retries_the_file_on_a_fresh_access_point() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| {
        f.wifi_resets.push_back(WifiReset {
            after_bytes: 5000,
            abort: true,
        });
    });
    let pocket = pocket(&sim).await;
    let (session, Rig { events, dialer, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let transfer = session.download(&rec(&names(1)[0], 20)).await.unwrap();
    assert_eq!(transfer.data, mp3_audio(20));
    assert_eq!(
        count(&events, |e| matches!(e, WifiEvent::Retrying { .. })),
        1
    );
    assert_eq!(dialer.attempts(), 2);
    assert_eq!(session.ap_starts(), 2);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_file_that_lost_bytes_on_the_way_is_retried() {
    let sim = device("1.8", 1);
    sim.faults(|f| f.lost_wifi_bytes.push_back(493));
    let pocket = pocket(&sim).await;
    let (session, Rig { events, .. }) = start(&pocket, &sim, options("1.8")).await;
    let mut session = session.unwrap();
    let transfer = session.download(&rec(&names(1)[0], 20)).await.unwrap();
    assert_eq!(transfer.data, mp3_audio(20));
    assert_eq!(
        count(
            &events,
            |e| matches!(e, WifiEvent::Retrying { reason } if reason.contains("493 went missing"))
        ),
        1
    );
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_file_that_stops_part_way_twice_fails() {
    let sim = device("1.8", 1);
    sim.faults(|f| f.lost_wifi_bytes.extend([493, 493]));
    let pocket = pocket(&sim).await;
    let (session, Rig { dialer, .. }) = start(&pocket, &sim, options("1.8")).await;
    let mut session = session.unwrap();
    let error = session.download(&rec(&names(1)[0], 20)).await.unwrap_err();
    assert!(
        matches!(error, Error::Wifi(WifiError::Incomplete(_))),
        "{error}"
    );
    assert_eq!(dialer.attempts(), 2);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_switch_that_sends_nothing_is_not_retried() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| f.silent_wifi_transfers = 1);
    let pocket = pocket(&sim).await;
    let (session, Rig { events, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let error = session.download(&rec(&names(1)[0], 20)).await.unwrap_err();
    assert!(
        matches!(&error, Error::Wifi(WifiError::Transfer(m)) if m.starts_with("no data")),
        "{error}"
    );
    assert_eq!(
        count(&events, |e| matches!(e, WifiEvent::Retrying { .. })),
        0
    );
    assert_eq!(
        sim.commands()
            .iter()
            .filter(|c| c.as_str() == "APP&U&WIFI")
            .count(),
        1
    );
    assert_eq!(session.ap_starts(), 1);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_is_also_dropped_fails() {
    let sim = device("1.8.9", 1);
    let reset = WifiReset {
        after_bytes: 0,
        abort: true,
    };
    sim.faults(|f| f.wifi_resets.extend([reset, reset]));
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let error = session.download(&rec(&names(1)[0], 20)).await.unwrap_err();
    assert!(
        matches!(error, Error::Wifi(WifiError::Dropped(_))),
        "{error}"
    );
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_first_raise_tries_again_when_the_device_ignores_wifio() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| f.ignored_wifi_ups = 1);
    let pocket = pocket(&sim).await;
    let (session, Rig { events, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    assert_eq!(count(&events, |e| *e == WifiEvent::AccessPointRetry), 1);
    session.download(&rec(&names(1)[0], 20)).await.unwrap();
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_restart_tries_again_when_the_device_ignores_wifio() {
    let sim = device("1.7.4", 2);
    sim.faults(|f| f.ignored_wifi_ups_after_restart = 1);
    let pocket = pocket(&sim).await;
    let (session, Rig { events, .. }) = start(&pocket, &sim, options("1.7.4")).await;
    let mut session = session.unwrap();
    for name in names(2) {
        session.download(&rec(&name, 20)).await.unwrap();
    }
    assert_eq!(count(&events, |e| *e == WifiEvent::AccessPointRetry), 1);
    session.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn starting_gives_up_after_its_tries_and_puts_everything_back() {
    let sim = device("1.8.9", 1);
    sim.faults(|f| f.ignored_wifi_ups = 3);
    let pocket = pocket(&sim).await;
    let (session, Rig { events, host, .. }) = start(&pocket, &sim, options("1.8.9")).await;
    let error = session.unwrap_err();
    assert!(
        matches!(error, Error::Wifi(WifiError::AccessPoint(_))),
        "{error}"
    );
    assert_eq!(count(&events, |e| *e == WifiEvent::AccessPointRetry), 2);
    assert_eq!(
        host.calls(),
        ["setup"],
        "nothing to restore before the credentials"
    );
}

#[tokio::test(start_paused = true)]
async fn the_heartbeat_pings_while_the_access_point_is_up() {
    let sim = device("1.8.9", 0);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let session = session.unwrap();
    tokio::time::sleep(Duration::from_secs(12)).await;
    session.close().await.unwrap();
    let pings = sim.commands().iter().filter(|c| *c == "APP&WPING").count();
    assert!(pings >= 2, "{pings}");
    tokio::time::sleep(Duration::from_secs(30)).await;
    let after = sim.commands().iter().filter(|c| *c == "APP&WPING").count();
    assert_eq!(after, pings, "no pings after close");
}

#[tokio::test(start_paused = true)]
async fn preflight_wants_known_firmware_and_some_battery() {
    let sim = SimulatedPocket::new().with_firmware("1.3.3");
    let p = pocket(&sim).await;
    let error = preflight(&p, false).await.unwrap_err();
    assert!(
        matches!(error, Error::Wifi(WifiError::UnsupportedFirmware(_))),
        "{error}"
    );
    assert_eq!(preflight(&p, true).await.unwrap().as_str(), "1.3.3");
    p.close().await;

    let sim = SimulatedPocket::new().with_battery(9);
    let p = pocket(&sim).await;
    assert!(matches!(
        preflight(&p, false).await.unwrap_err(),
        Error::Wifi(WifiError::LowBattery(9))
    ));
}

#[test]
fn files_per_session_follows_the_firmware() {
    for (firmware, files) in [("1.8.9", 2), ("1.8.0", 2), ("1.7.4", 1), ("2.0.0", 1)] {
        assert_eq!(
            WifiOptions::for_firmware(&Firmware::new(firmware)).files_per_session,
            files
        );
    }
}

fn jobs(dir: &std::path::Path, names: &[String]) -> Vec<Job> {
    names
        .iter()
        .map(|name| Job {
            recording: rec(name, 20),
            path: dir.join(DATE).join(format!("{name}.mp3")),
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_batch_saves_verified_wifi_copies() {
    let dir = tempfile::tempdir().unwrap();
    let sim = device("1.8.9", 3);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let report = download_each(&mut session, &jobs(dir.path(), &names(3)), |_| {}).await;
    session.close().await.unwrap();
    assert_eq!(report.saved.len(), 3);
    for saved in &report.saved {
        let sidecar = Sidecar::read(&saved.path).unwrap();
        assert!(sidecar.verified);
        assert_eq!(sidecar.transport, Via::Wifi);
        assert_eq!(sidecar.duration_s, 20);
    }
}

#[tokio::test(start_paused = true)]
async fn a_transfer_error_with_the_link_up_moves_on() {
    let dir = tempfile::tempdir().unwrap();
    let sim = device("1.8.9", 2);
    let reset = WifiReset {
        after_bytes: 5000,
        abort: true,
    };
    sim.faults(|f| f.wifi_resets.extend([reset, reset]));
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let report = download_each(&mut session, &jobs(dir.path(), &names(2)), |_| {}).await;
    session.close().await.unwrap();
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.saved.len(), 1);
    assert!(!report.link_lost);
    assert!(!jobs(dir.path(), &names(2))[0].path.exists());
}

#[tokio::test(start_paused = true)]
async fn a_file_that_cannot_be_written_is_not_fetched_again() {
    let dir = tempfile::tempdir().unwrap();
    let sim = device("1.8.9", 2);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let mut jobs = jobs(dir.path(), &names(2));
    let blocker = dir.path().join("a file, not a folder");
    std::fs::write(&blocker, b"").unwrap();
    jobs[0].path = blocker.join("unwritable.mp3");
    let report = download_each(&mut session, &jobs, |_| {}).await;
    let starts = session.ap_starts();
    session.close().await.unwrap();
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.saved.len(), 1);
    assert!(!report.link_lost);
    assert_eq!(
        sim.commands()
            .iter()
            .filter(|c| c.as_str() == "APP&U&WIFI")
            .count(),
        2,
        "one switch per file"
    );
    assert_eq!(starts, 1, "two files fit one access point session on 1.8");
}

#[tokio::test(start_paused = true)]
async fn a_lost_link_stops_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let sim = device("1.8.9", 3);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
    let mut session = session.unwrap();
    let mut first = true;
    let dropper = sim.clone();
    let report = download_each(&mut session, &jobs(dir.path(), &names(3)), |e| {
        if let WifiBatchEvent::Started { .. } = e
            && !std::mem::replace(&mut first, false)
        {
            dropper.drop_link();
        }
    })
    .await;
    let _ = session.close().await;
    assert!(report.link_lost);
    assert_eq!(report.saved.len(), 1);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.not_attempted.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_access_point_that_never_comes_back_stops_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let sim = device("1.7.4", 3);
    sim.faults(|f| f.ignored_wifi_ups_after_restart = 3);
    let pocket = pocket(&sim).await;
    let (session, _rig) = start(&pocket, &sim, options("1.7.4")).await;
    let mut session = session.unwrap();
    let report = download_each(&mut session, &jobs(dir.path(), &names(3)), |_| {}).await;
    session.close().await.unwrap();
    assert!(!report.link_lost);
    assert_eq!(report.saved.len(), 1);
    assert!(matches!(
        report.failed[0].1,
        Error::Wifi(WifiError::AccessPoint(_))
    ));
    assert_eq!(report.not_attempted.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_file_announced_empty_or_far_too_short_is_not_saved() {
    for size in [0, 20_000] {
        let sim = SimulatedPocket::new();
        sim.add_recording_listed_as(DATE, "PH261201000000", vec![0xff; size], 60);
        let pocket = pocket(&sim).await;
        let (session, _rig) = start(&pocket, &sim, options("1.8.9")).await;
        let mut session = session.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.mp3");
        let job = Job {
            recording: rec("PH261201000000", 60),
            path: path.clone(),
        };
        let report = download_each(&mut session, &[job], |_| {}).await;
        assert_eq!((report.saved.len(), report.failed.len()), (0, 1), "{size}");
        assert!(crate::store::needs_download(&path), "{size}");
    }
}
