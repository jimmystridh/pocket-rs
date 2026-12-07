//! doctor: upstream's `test_doctor.py`, as far as the device goes.

use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::wifi::host::CommandOutput;

use super::{DATE, Env, NAME};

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
