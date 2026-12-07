//! wifi-transfer, wifi-discover.

use std::net::Ipv4Addr;
use std::time::Duration;

use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::store::{Sidecar, Via};
use pocket_voice_recorder::wifi::host::BackendKind;

use super::{DATE, Env, LATER, LATER_DATE, NAME, NONE, OTHER, audio_of, files_below};

/// Long enough that the transfer is still going when the app switches it to WiFi, as
/// on the real device, whose Bluetooth is much slower than the simulator's.
fn two_recordings() -> SimulatedPocket {
    SimulatedPocket::new()
        .with_recording(DATE, NAME, 20)
        .with_recording(LATER_DATE, LATER, 15)
}

#[tokio::test(start_paused = true)]
async fn transfers_everything_and_puts_the_wifi_back() {
    let env = Env::with(two_recordings());
    let run = env.run(&["wifi-transfer"]).await.ok();
    assert!(run.out.contains("2 downloaded, 0 failed"), "{}", run.text());
    for (date, name) in [(DATE, NAME), (LATER_DATE, LATER)] {
        let path = env.recording_path(date, name);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            audio_of(env.pocket(), date, name)
        );
        let sidecar = Sidecar::read(&path).unwrap();
        assert!(sidecar.verified);
        assert_eq!(sidecar.transport, Via::Wifi);
    }
    let calls = env.sim.host.calls();
    assert_eq!(calls.first().map(String::as_str), Some("setup"));
    assert_eq!(calls.last().map(String::as_str), Some("restore"));
    assert_eq!(*env.sim.backends.lock().unwrap(), [BackendKind::Auto]);
}

#[tokio::test(start_paused = true)]
async fn the_backend_comes_from_the_flag_or_the_config() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 20));
    let mut config = env.config();
    config.push_str("\n[wifi]\nbackend = \"manual\"\n");
    env.write_config(&config);
    env.run(&["wifi-transfer"]).await.ok();
    env.run(&["wifi-transfer", "--overwrite", "--wifi", "networkmanager"])
        .await
        .ok();
    assert_eq!(
        *env.sim.backends.lock().unwrap(),
        [BackendKind::Manual, BackendKind::NetworkManager]
    );
}

#[tokio::test(start_paused = true)]
async fn one_recording_to_a_file() {
    let env = Env::with(two_recordings());
    let target = env.dir.path().join("one.mp3");
    env.run(&[
        "wifi-transfer",
        "--date",
        DATE,
        "--timestamp",
        NAME,
        "-o",
        target.to_str().unwrap(),
    ])
    .await
    .ok();
    assert_eq!(
        std::fs::read(&target).unwrap(),
        audio_of(env.pocket(), DATE, NAME)
    );
    assert_eq!(files_below(&env.output()), NONE);
}

#[tokio::test(start_paused = true)]
async fn nothing_to_do_never_touches_the_wifi() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 20));
    env.run(&["download-all"]).await.ok();
    let run = env.run(&["wifi-transfer"]).await.ok();
    assert!(run.out.contains("all already downloaded"), "{}", run.out);
    assert_eq!(env.sim.host.calls(), NONE);
}

#[tokio::test(start_paused = true)]
async fn untested_firmware_needs_force() {
    let env = Env::with(two_recordings().with_firmware("1.3.0"));
    let run = env.run(&["wifi-transfer"]).await.failed(1);
    assert!(run.err.contains("firmware 1.3.0"), "{}", run.err);
    assert_eq!(env.sim.host.calls(), NONE);
}

#[tokio::test(start_paused = true)]
async fn a_low_battery_stops_it_before_anything_changes() {
    let env = Env::with(two_recordings().with_battery(5));
    let run = env.run(&["wifi-transfer"]).await.failed(1);
    assert!(run.err.contains("battery is at 5%"), "{}", run.err);
    assert_eq!(env.sim.host.calls(), NONE);
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_mid_transfer_still_puts_the_wifi_back() {
    let mut env = Env::with(two_recordings());
    env.sim.interrupt_after = Some(Duration::from_secs(3));
    let run = env.run(&["wifi-transfer"]).await.failed(130);
    assert!(run.err.contains("interrupted"), "{}", run.err);
    let calls = env.sim.host.calls();
    assert!(calls.contains(&"setup".to_owned()), "{calls:?}");
    assert_eq!(
        calls.last().map(String::as_str),
        Some("restore"),
        "{calls:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn delete_after_clears_the_batch() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["wifi-transfer", "--delete-after", "--json"])
        .await
        .ok();
    assert_eq!(run.json()["deleted"]["deleted"], 2);
    assert_eq!(env.pocket().recording_ids(), NONE);
}

#[tokio::test]
async fn delete_after_is_for_a_batch() {
    let env = Env::with(two_recordings());
    env.run(&[
        "wifi-transfer",
        "--delete-after",
        "--date",
        DATE,
        "--timestamp",
        NAME,
    ])
    .await
    .failed(2);
    env.run(&["wifi-transfer", "-o", "x.mp3"]).await.failed(2);
}

#[tokio::test]
async fn discover_refuses_to_sweep_off_the_device_network() {
    let env = Env::new();
    env.sim
        .system
        .set_address(Some(Ipv4Addr::new(192, 168, 1, 20)));
    let run = env.run(&["wifi-discover", "--json"]).await.ok();
    assert_eq!(run.json()["swept"], false);
    assert!(
        run.err.contains("not on 192.168.200.1's network"),
        "{}",
        run.err
    );

    env.sim.system.set_address(None);
    let run = env.run(&["wifi-discover"]).await.ok();
    assert!(run.err.contains("no route"), "{}", run.err);
}

#[tokio::test]
async fn discover_finds_a_listening_port() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let env = Env::new();
    env.sim.system.set_address(Some(Ipv4Addr::LOCALHOST));
    let run = env
        .run(&[
            "wifi-discover",
            "--host",
            "127.0.0.1",
            "--start-port",
            &port,
            "--end-port",
            &port,
            "--json",
        ])
        .await
        .ok();
    let value = run.json();
    assert_eq!(value["open"][0].to_string(), port);
    assert_eq!(value["reliable"], true);
}

#[tokio::test]
async fn discover_checks_the_port_range() {
    let env = Env::new();
    env.run(&[
        "wifi-discover",
        "--start-port",
        "10",
        "--end-port",
        "5",
        "--force",
    ])
    .await
    .failed(1);
}

#[tokio::test(start_paused = true)]
async fn a_lost_link_stops_the_batch_still_summarises_and_deletes_nothing() {
    let env = Env::with(two_recordings().with_recording(DATE, OTHER, 20));
    let first = env.recording_path(DATE, NAME);
    let pocket = env.pocket().clone();
    let drop_after_the_first = async {
        tokio::time::timeout(Duration::from_secs(600), async {
            while !first.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the first recording never arrived");
        pocket.drop_link();
    };
    let (run, ()) = tokio::join!(
        env.run(&["wifi-transfer", "--delete-after"]),
        drop_after_the_first
    );
    let run = run.failed(1);
    assert!(run.out.contains("1 downloaded"), "{}", run.text());
    assert!(run.err.contains("were not attempted"), "{}", run.err);
    assert!(
        run.err.contains("not deleting anything from the device"),
        "{}",
        run.err
    );
    assert_eq!(env.pocket().recording_ids().len(), 3);
    let mp3s: Vec<String> = files_below(&env.output())
        .into_iter()
        .filter(|f| std::path::Path::new(f).extension() == Some("mp3".as_ref()))
        .collect();
    assert_eq!(mp3s, [format!("{DATE}/{NAME}.mp3")]);
}

#[tokio::test(start_paused = true)]
async fn delete_after_with_nothing_to_download_does_not_wait_or_touch_the_wifi() {
    let env = Env::with(two_recordings());
    env.run(&["download-all"]).await.ok();
    let started = tokio::time::Instant::now();
    let run = env
        .run(&["wifi-transfer", "--delete-after", "--json"])
        .await
        .ok();
    assert_eq!(run.json()["deleted"]["deleted"], 2);
    assert_eq!(env.sim.host.calls(), NONE);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn already_downloaded_recordings_are_counted_in_one_line() {
    let env = Env::with(two_recordings());
    env.run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    let run = env.run(&["wifi-transfer"]).await.ok();
    assert!(
        run.out
            .contains("1 recording(s) to download (1 already downloaded)"),
        "{}",
        run.out
    );
    assert!(!run.text().contains(NAME), "{}", run.text());
}

#[tokio::test(start_paused = true)]
async fn since_that_matches_nothing_says_so() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["wifi-transfer", "--since", "2027-01-01"])
        .await
        .ok();
    assert!(
        run.out
            .contains("No recordings from 2027-01-01 on (2 on the device)."),
        "{}",
        run.out
    );
    assert_eq!(env.sim.host.calls(), NONE);
}

#[tokio::test(start_paused = true)]
async fn an_empty_device_says_so() {
    let env = Env::new();
    let run = env.run(&["wifi-transfer"]).await.ok();
    assert!(
        run.out.contains("No recordings on the device."),
        "{}",
        run.out
    );
    assert_eq!(env.sim.host.calls(), NONE);
}

#[tokio::test(start_paused = true)]
async fn an_existing_single_file_is_left_alone() {
    let env = Env::with(two_recordings());
    let target = env.dir.path().join("one.mp3");
    std::fs::write(&target, b"mine").unwrap();
    let run = env
        .run(&[
            "wifi-transfer",
            "--date",
            DATE,
            "--timestamp",
            NAME,
            "-o",
            target.to_str().unwrap(),
        ])
        .await
        .ok();
    assert!(
        run.text()
            .contains("already exists (--overwrite downloads it again)"),
        "{}",
        run.text()
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    assert_eq!(env.sim.host.calls(), NONE);
}

async fn closed_port() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port().to_string()
}

#[tokio::test]
async fn discover_sweeps_off_the_network_when_forced() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let env = Env::new();
    env.sim
        .system
        .set_address(Some(Ipv4Addr::new(192, 168, 1, 20)));
    let run = env
        .run(&[
            "wifi-discover",
            "--host",
            "127.0.0.1",
            "--start-port",
            &port,
            "--end-port",
            &port,
            "--force",
            "--json",
        ])
        .await
        .ok();
    let value = run.json();
    assert_eq!(value["swept"], true);
    assert_eq!(value["open"][0].to_string(), port);
}

#[tokio::test]
async fn discover_reports_an_empty_sweep_without_claiming_failure() {
    let port = closed_port().await;
    let env = Env::new();
    env.sim.system.set_address(Some(Ipv4Addr::LOCALHOST));
    let args = [
        "wifi-discover",
        "--host",
        "127.0.0.1",
        "--start-port",
        &port,
        "--end-port",
        &port,
    ];
    let run = env.run(&args).await.ok();
    assert!(run.out.contains("Nothing listening"), "{}", run.out);
    let value = env
        .run(&[&args[..], &["--json"]].concat())
        .await
        .ok()
        .json();
    assert_eq!(value["swept"], true);
    assert_eq!(value["open"], serde_json::json!([]));
    assert_eq!(value["reliable"], true);
}
