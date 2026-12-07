//! doctor: upstream's `test_doctor.py`, as far as the device goes.

use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::wifi::host::CommandOutput;

use super::{DATE, Env, NAME, with_duplicates};

fn line<'a>(run: &'a super::Run, area: &str) -> Vec<&'a str> {
    run.out.lines().filter(|l| l.contains(area)).collect()
}

#[tokio::test(start_paused = true)]
async fn a_good_setup_passes() {
    let env = Env::new();
    for program in ["nmcli", "netsh", "networksetup", "bluetoothctl"] {
        env.sim.system.reply(
            program,
            CommandOutput::ok("Controller 00:11 (public)\n\tPowered: yes\nWi-Fi\nen0\n"),
        );
    }
    let run = env.run(&["doctor", "--connect"]).await.ok();
    assert!(run.out.contains("All good."), "{}", run.out);
    assert!(run.out.contains("Found PKT01_GREY_SIM00001"));
    assert!(
        run.out
            .contains("Authenticated. Firmware 1.8.9, battery 80%")
    );
    assert!(run.out.contains("1.8.9: everything works"));
}

#[tokio::test(start_paused = true)]
async fn missing_settings_fail() {
    let env = Env::unconfigured(SimulatedPocket::new());
    let run = env.run(&["doctor", "--no-scan", "--json"]).await.failed(1);
    let value = run.json();
    let statuses: Vec<(&str, &str)> = value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["area"].as_str().unwrap(), c["status"].as_str().unwrap()))
        .collect();
    assert!(statuses.contains(&("Config", "warn")), "{statuses:?}");
    assert!(statuses.contains(&("Device", "fail")), "{statuses:?}");
}

#[tokio::test(start_paused = true)]
async fn a_config_that_does_not_parse() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.write_config("[device\n");
    let run = env.run(&["doctor"]).await.failed(1);
    assert!(run.out.contains("does not parse"), "{}", run.out);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_config_others_can_read() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::new();
    std::fs::set_permissions(env.config_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let run = env.run(&["doctor", "--no-scan"]).await;
    assert!(run.out.contains("readable by others"), "{}", run.out);
    assert!(run.out.contains("chmod 600"));
}

#[tokio::test(start_paused = true)]
async fn the_recordings_folder_reports_what_needs_attention() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 2));
    env.pocket().faults(|f| f.unannounced_transfers = 3);
    env.run(&["download-all"]).await.ok();
    let run = env.run(&["doctor", "--no-scan"]).await;
    let lines = line(&run, "Recordings");
    assert!(
        lines.iter().any(|l| l.contains("1 recording(s)")),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("could not be checked against the device's size"),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn the_recordings_folder_not_there_yet() {
    let env = Env::new();
    let run = env.run(&["doctor", "--no-scan"]).await;
    assert!(
        run.out.contains("created on the first download"),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn the_scan_flags_other_pockets() {
    let env = Env::new();
    env.write_config(
        &env.config()
            .replace(SimulatedPocket::ADDRESS, "SOMEONE-ELSE"),
    );
    let run = env.run(&["doctor"]).await;
    assert!(
        run.out
            .contains("The configured device is not in range, but these are"),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn the_scan_without_a_pocket() {
    let env = Env::new();
    env.pocket().set_advertising(false);
    let run = env.run(&["doctor"]).await;
    assert!(
        run.out.contains("No Pocket in range after 8s"),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn connect_reports_a_refused_key() {
    let env = Env::with(SimulatedPocket::new().with_key("OTHERKEY12345678"));
    let run = env
        .run(&["doctor", "--no-scan", "--connect"])
        .await
        .failed(1);
    assert!(run.out.contains("refused the session key"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn untested_firmware_is_a_warning() {
    let env = Env::with(SimulatedPocket::new().with_firmware("2.0.1"));
    let run = env.run(&["doctor", "--no-scan", "--connect"]).await;
    assert!(run.out.contains("2.0.1 has not been tested"), "{}", run.out);
}

fn statuses(run: &super::Run) -> Vec<(String, String)> {
    run.json()["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["area"].as_str().unwrap().to_owned(),
                c["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn has(run: &super::Run, area: &str, status: &str) -> bool {
    statuses(run).contains(&(area.to_owned(), status.to_owned()))
}

#[tokio::test(start_paused = true)]
async fn a_device_without_a_key_fails_and_a_short_key_warns() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.write_config(&format!(
        "[device]\naddress = \"{}\"\n",
        SimulatedPocket::ADDRESS
    ));
    let run = env.run(&["doctor", "--no-scan", "--json"]).await.failed(1);
    assert!(has(&run, "Device", "fail"), "{:?}", statuses(&run));

    env.write_config(&format!(
        "[device]\naddress = \"{}\"\nsession_key = \"short\"\n",
        SimulatedPocket::ADDRESS
    ));
    let run = env.run(&["doctor", "--no-scan", "--json"]).await;
    assert!(has(&run, "Device", "warn"), "{:?}", statuses(&run));
}

#[tokio::test(start_paused = true)]
async fn recordings_with_the_1_8_9_duplicates_point_at_repair() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 2));
    let clean = env.pocket().recording(DATE, NAME).unwrap();
    let folder = env.output().join(DATE);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("broken.mp3"), with_duplicates(&clean)).unwrap();
    std::fs::write(folder.join("fine.mp3"), &clean).unwrap();
    let run = env.run(&["doctor", "--no-scan"]).await;
    assert!(
        run.out
            .contains("1 recording(s) have the firmware 1.8.9 duplicates"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains(&format!("pocket repair '{}'", env.output().display())),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn a_weak_signal_is_a_warning() {
    let env = Env::new();
    env.pocket().set_rssi(-92);
    let run = env.run(&["doctor"]).await;
    let bluetooth = line(&run, "Bluetooth");
    assert!(
        bluetooth.iter().any(|l| l.contains("signal -92 dBm")),
        "{}",
        run.out
    );
    assert!(run.out.contains("move the device closer"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn a_failed_scan_fails() {
    let mut env = Env::new();
    env.sim.no_adapter = true;
    let run = env.run(&["doctor", "--json"]).await.failed(1);
    let value = run.json();
    // On Linux an adapter check comes first; the scan's is the one that fails.
    let scan = value["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["area"] == "Bluetooth"
                && c["message"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("Scanning failed"))
        })
        .unwrap_or_else(|| panic!("no failed scan in {value}"));
    assert_eq!(scan["status"], "fail");
}

#[tokio::test(start_paused = true)]
async fn connect_reports_storage_and_a_low_battery() {
    let env = Env::with(SimulatedPocket::new().with_battery(9));
    let run = env.run(&["doctor", "--no-scan", "--connect"]).await;
    assert!(run.out.contains("186 of 61,032 MB used"), "{}", run.out);
    assert!(run.out.contains("Battery at 9%"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn connect_reports_a_device_it_cannot_reach() {
    let env = Env::new();
    env.pocket().faults(|f| f.failed_connects = 100);
    let run = env
        .run(&["doctor", "--no-scan", "--connect"])
        .await
        .failed(1);
    assert!(run.out.contains("Could not connect"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn connect_is_skipped_without_a_device() {
    let env = Env::unconfigured(SimulatedPocket::new());
    let run = env
        .run(&["doctor", "--no-scan", "--connect", "--json"])
        .await;
    assert!(has(&run, "Connection", "info"), "{:?}", statuses(&run));
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn warnings_alone_exit_0() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::new();
    std::fs::set_permissions(env.config_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let run = env.run(&["doctor", "--no-scan"]).await.ok();
    assert!(run.out.contains("→ chmod 600"), "{}", run.out);
    assert!(run.out.contains("0 problem(s), "), "{}", run.out);
}
