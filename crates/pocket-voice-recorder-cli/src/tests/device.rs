//! status, time, usb, list, scan, and what every device command shares.

use pocket_voice_recorder::lock::DeviceLock;
use pocket_voice_recorder::sim::SimulatedPocket;

use super::{DATE, Env, LATER, LATER_DATE, NAME, NONE, two_recordings};

#[tokio::test(start_paused = true)]
async fn status_shows_battery_firmware_storage_and_state() {
    let env = Env::new();
    let run = env.run(&["status"]).await.ok();
    assert!(run.out.contains("Battery:   80%"), "{}", run.out);
    assert!(
        run.out
            .contains("Firmware:  1.8.9 (Bluetooth and WiFi transfer)")
    );
    assert!(
        run.out.contains("Storage:   186 of 61,032 MB used (0%)"),
        "{}",
        run.out
    );
    assert!(run.out.contains("State:     Idle"));
    assert_eq!(env.pocket().clock(), None);
}

#[tokio::test(start_paused = true)]
async fn status_as_json() {
    let env = Env::new();
    let value = env.run(&["status", "--json"]).await.ok().json();
    assert_eq!(value["battery"], 80);
    assert_eq!(value["firmware"], "1.8.9");
    assert_eq!(value["storage"]["total_mb"], 61_032);
    assert_eq!(value["state"], "idle");
    assert_eq!(value["clock_set"], false);
}

#[tokio::test(start_paused = true)]
async fn status_can_set_the_clock() {
    let env = Env::new();
    let run = env.run(&["status", "--sync-time"]).await.ok();
    assert!(run.out.contains("Clock:"));
    assert!(env.pocket().clock().is_some());
}

#[tokio::test(start_paused = true)]
async fn time_sync_sets_the_clock() {
    let env = Env::new();
    env.run(&["time", "sync"]).await.ok();
    let clock = env.pocket().clock().unwrap();
    assert_eq!(clock.len(), 14, "{clock}");
}

#[tokio::test(start_paused = true)]
async fn a_refused_key_says_so_and_fails() {
    let env = Env::with(SimulatedPocket::new().with_key("OTHERKEY12345678"));
    let run = env.run(&["status"]).await.failed(1);
    assert!(run.err.contains("session key"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn without_a_device_it_says_how_to_set_one_up() {
    let env = Env::unconfigured(SimulatedPocket::new());
    let run = env.run(&["status"]).await.failed(1);
    assert!(run.err.contains("pocket setup"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn flags_and_environment_name_the_device_without_a_config() {
    let mut env = Env::unconfigured(SimulatedPocket::new());
    env.vars = env
        .vars
        .clone()
        .with("POCKET_SESSION_KEY", SimulatedPocket::KEY);
    env.run(&["status", "--address", SimulatedPocket::ADDRESS])
        .await
        .ok();
}

#[tokio::test(start_paused = true)]
async fn a_second_process_is_turned_away() {
    let env = Env::new();
    let lock_path = env
        .dir
        .path()
        .join("state/pocket-voice-recorder/device.lock");
    let _held = DeviceLock::acquire(&lock_path, "pid 1 (download-all)").unwrap();
    let run = env.run(&["status"]).await.failed(1);
    assert!(run.err.contains("pid 1 (download-all)"), "{}", run.err);
    assert_eq!(env.pocket().commands(), NONE);
}

// Upstream `test_cli.py`: the usb command.

#[tokio::test(start_paused = true)]
async fn usb_status_only_queries() {
    let env = Env::new();
    let run = env.run(&["usb"]).await.ok();
    assert!(run.out.contains("USB mass storage: off"));
    assert!(!env.pocket().usb());
    assert!(
        env.pocket()
            .commands()
            .iter()
            .all(|c| !c.starts_with("APP&USB&")),
        "{:?}",
        env.pocket().commands()
    );
}

#[tokio::test(start_paused = true)]
async fn usb_on_and_off_switch_it() {
    let env = Env::new();
    let run = env.run(&["usb", "on", "--json"]).await.ok();
    assert_eq!(run.json()["usb"], true);
    assert!(env.pocket().usb());
    env.run(&["usb", "off"]).await.ok();
    assert!(!env.pocket().usb());
}

#[tokio::test(start_paused = true)]
async fn usb_with_a_refused_key_fails() {
    let env = Env::with(SimulatedPocket::new().with_key("OTHERKEY12345678"));
    env.run(&["usb", "on"]).await.failed(1);
    assert!(!env.pocket().usb());
}

#[tokio::test(start_paused = true)]
async fn usb_asks_again_when_the_switch_reply_has_no_state() {
    let env = Env::new();
    env.pocket().faults(|f| f.stateless_usb_replies = 1);
    let run = env.run(&["usb", "on"]).await.ok();
    assert!(run.out.contains("USB mass storage: on"), "{}", run.out);
    let usb: Vec<String> = env
        .pocket()
        .commands()
        .into_iter()
        .filter(|c| c.contains("USB"))
        .collect();
    assert_eq!(usb, ["APP&USB&1", "APP&GET&USB"]);
}

#[tokio::test(start_paused = true)]
async fn usb_that_does_not_switch_fails() {
    let env = Env::new();
    env.pocket().faults(|f| f.stuck_usb = true);
    let run = env.run(&["usb", "on"]).await.failed(1);
    assert!(run.out.contains("USB mass storage: off"), "{}", run.out);
    assert!(
        run.err.contains("did not switch USB mass storage on"),
        "{}",
        run.err
    );
}

#[tokio::test(start_paused = true)]
async fn usb_without_an_answer_fails() {
    let env = Env::new();
    env.pocket().faults(|f| f.silent_usb_queries = 1);
    let run = env.run(&["usb"]).await.failed(1);
    assert!(
        run.err.contains("did not report a USB state"),
        "{}",
        run.err
    );
}

#[tokio::test(start_paused = true)]
async fn list_shows_recordings_and_their_copies() {
    let env = Env::with(two_recordings());
    let run = env.run(&["list"]).await.ok();
    assert!(
        run.out.contains(NAME) && run.out.contains(LATER),
        "{}",
        run.out
    );
    assert!(run.out.contains("2 recording(s)"));

    env.run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    let value = env.run(&["list", "--json"]).await.ok().json();
    let local: Vec<(&str, &str)> = value["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["name"].as_str().unwrap(), r["local"].as_str().unwrap()))
        .collect();
    assert_eq!(local, [(NAME, "verified"), (LATER, "-")]);
}

#[tokio::test(start_paused = true)]
async fn list_of_one_date() {
    let env = Env::with(two_recordings());
    let run = env.run(&["list", "--date", LATER_DATE]).await.ok();
    assert!(
        run.out.contains(LATER) && !run.out.contains(NAME),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn list_warns_about_an_unfinished_listing() {
    let env = Env::with(two_recordings());
    env.pocket().faults(|f| f.truncated_listings = 1);
    let run = env.run(&["list", "--date", DATE]).await.ok();
    assert!(run.err.contains("did not finish"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn list_on_an_empty_device() {
    let env = Env::new();
    let run = env.run(&["list"]).await.ok();
    assert!(run.out.contains("No recordings on the device."));
}

#[tokio::test(start_paused = true)]
async fn scan_finds_the_pocket() {
    let env = Env::new();
    let run = env.run(&["scan", "--timeout", "2"]).await.ok();
    assert!(run.out.contains("PKT01_GREY_SIM00001"), "{}", run.out);
    assert!(run.out.contains(SimulatedPocket::ADDRESS));

    let value = env
        .run(&["scan", "--json", "--timeout", "1"])
        .await
        .ok()
        .json();
    assert_eq!(value["devices"][0]["pocket"], true);
}

#[tokio::test(start_paused = true)]
async fn scan_says_what_to_do_when_nothing_is_found() {
    let env = Env::new();
    env.pocket().set_advertising(false);
    let run = env.run(&["scan", "--timeout", "1"]).await.ok();
    assert!(run.out.contains("No Pocket found"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_stops_a_command_with_130() {
    let mut env = Env::new();
    env.sim.interrupt_after = Some(std::time::Duration::from_secs(1));
    let run = env.run(&["scan", "--timeout", "10"]).await.failed(130);
    assert!(run.err.contains("interrupted"));
}

#[tokio::test]
async fn help_goes_to_stdout_and_succeeds() {
    let env = Env::new();
    let run = env.run(&["--help"]).await.ok();
    assert!(run.out.contains("Usage: pocket"), "{}", run.out);
    let run = env.run(&["download-all", "--help"]).await.ok();
    assert!(run.out.contains("--delete-after"));
}

#[tokio::test]
async fn a_usage_error_exits_2() {
    let env = Env::new();
    let run = env.run(&["frobnicate"]).await.failed(2);
    assert!(run.err.contains("frobnicate"));
}

#[tokio::test]
async fn completions_are_printed() {
    let env = Env::new();
    let run = env.run(&["completions", "bash"]).await.ok();
    assert!(
        run.out.contains("_pocket"),
        "{}",
        &run.out[..200.min(run.out.len())]
    );
}
