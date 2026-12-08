//! record start, pause, resume, stop, listen; events; status of a recording.

use std::time::Duration;

use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::{DeviceState, Mode};
use tokio::time::sleep;

use super::Env;

/// The recording on the device, once stopped, by its name.
pub(crate) fn recorded(pocket: &SimulatedPocket, name: &str) -> Vec<u8> {
    let id = pocket
        .recording_ids()
        .into_iter()
        .find(|id| id.ends_with(name))
        .unwrap_or_else(|| panic!("{name} on the device"));
    let (date, name) = id.split_once('/').unwrap();
    pocket.recording(date, name).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_recording_is_started_paused_resumed_and_stopped() {
    let env = Env::new();
    let started = env.run(&["record", "start", "--json"]).await.ok().json();
    let name = started["name"].as_str().unwrap().to_owned();
    assert_eq!(started["mode"], "CON");
    assert_eq!(name.len(), 14, "{name}");
    assert_eq!(env.pocket().device_state(), DeviceState::Recording);

    let run = env.run(&["record", "pause"]).await.ok();
    assert!(run.out.contains("Paused."), "{}", run.out);
    assert_eq!(env.pocket().device_state(), DeviceState::Paused);

    env.run(&["record", "resume"]).await.ok();
    assert_eq!(env.pocket().device_state(), DeviceState::Recording);

    sleep(Duration::from_secs(2)).await;
    let run = env.run(&["record", "stop"]).await.ok();
    assert!(run.out.contains("Stopped."), "{}", run.out);
    assert_eq!(env.pocket().device_state(), DeviceState::Idle);
    assert!(recorded(env.pocket(), &name).len() > 1000);
}

#[tokio::test(start_paused = true)]
async fn the_name_follows_the_side_switch() {
    let env = Env::new();
    env.pocket().set_mode(Mode::Call);
    let run = env.run(&["record", "start"]).await.ok();
    assert!(run.out.contains("(call mode)"), "{}", run.out);
    let (name, _) = env.pocket().current_recording().unwrap();
    assert!(name.starts_with("PH"), "{name}");
}

#[tokio::test(start_paused = true)]
async fn a_change_the_device_cannot_make_says_why() {
    let env = Env::new();
    let run = env.run(&["record", "pause"]).await.failed(1);
    assert!(
        run.err
            .contains("cannot pause a recording while the Pocket is idle"),
        "{}",
        run.err
    );
    let run = env.run(&["record", "stop", "--json"]).await.ok();
    assert_eq!(run.json()["stopped"], false);

    env.pocket().press_record();
    let run = env.run(&["record", "start"]).await.failed(1);
    assert!(
        run.err.contains("while the Pocket is recording"),
        "{}",
        run.err
    );
}

#[tokio::test(start_paused = true)]
async fn status_shows_the_switch_and_the_recording_under_way() {
    let env = Env::new();
    let value = env.run(&["status", "--json"]).await.ok().json();
    assert_eq!(value["mode"], "CON");
    assert_eq!(value["recording"], serde_json::Value::Null);

    env.pocket().press_record();
    sleep(Duration::from_secs(65)).await;
    let (name, _) = env.pocket().current_recording().unwrap();
    let run = env.run(&["status"]).await.ok();
    assert!(run.out.contains("Switch:    conversation"), "{}", run.out);
    assert!(
        run.out.contains(&format!("Recording: {name}, 1:0")),
        "{}",
        run.out
    );
    let value = env.run(&["status", "--json"]).await.ok().json();
    assert_eq!(value["state"], "recording");
    assert_eq!(value["recording"]["name"], name.as_str());
}

#[tokio::test(start_paused = true)]
async fn listen_writes_the_recording_as_it_is_made() {
    let env = Env::new();
    let out = env.dir.path().join("live.mp3");
    let path = out.to_string_lossy().into_owned();
    let device = async {
        sleep(Duration::from_secs(1)).await;
        env.pocket().press_record();
        sleep(Duration::from_secs(3)).await;
        env.pocket().press_pause();
        sleep(Duration::from_secs(1)).await;
        env.pocket().press_pause();
        sleep(Duration::from_secs(2)).await;
        let (name, _) = env.pocket().current_recording().unwrap();
        env.pocket().press_record();
        name
    };
    let args = ["record", "listen", "-o", &path];
    let (run, name) = tokio::join!(env.run(&args), device);
    let run = run.ok();
    assert!(run.err.contains("Waiting for a recording"), "{}", run.err);
    let heard = std::fs::read(&out).unwrap();
    assert!(heard.len() > 1000, "{}", heard.len());
    assert_eq!(
        heard,
        recorded(env.pocket(), &name),
        "byte for byte the file"
    );
}

#[tokio::test(start_paused = true)]
async fn listen_joins_a_recording_under_way() {
    let env = Env::new();
    env.pocket().press_record();
    sleep(Duration::from_secs(5)).await;
    let (name, so_far) = env.pocket().current_recording().unwrap();
    let device = async {
        sleep(Duration::from_secs(4)).await;
        env.pocket().press_record();
    };
    let out = env.dir.path().join("rest.mp3");
    let path = out.to_string_lossy().into_owned();
    let args = ["record", "listen", "-o", &path];
    let (run, ()) = tokio::join!(env.run(&args), device);
    let run = run.ok();
    assert!(
        run.err.contains(&format!("Listening to {name}, 0:0")),
        "{}",
        run.err
    );
    let heard = std::fs::read(&out).unwrap();
    let whole = recorded(env.pocket(), &name);
    assert!(heard.len() > 1000, "{}", heard.len());
    assert!(whole.ends_with(&heard), "the rest of it");
    assert!(whole.len() >= so_far.len() + heard.len());
}

#[tokio::test(start_paused = true)]
async fn events_follow_the_device_until_interrupted() {
    let mut env = Env::new();
    env.sim.interrupt_after = Some(Duration::from_secs(20));
    let device = async {
        sleep(Duration::from_secs(1)).await;
        env.pocket().set_mode(Mode::Call);
        env.pocket().press_record();
        sleep(Duration::from_secs(2)).await;
        env.pocket().press_pause();
        env.pocket().press_pause();
        env.pocket().press_record();
    };
    let (run, ()) = tokio::join!(env.run(&["events", "--json"]), device);
    let run = run.ok();
    let events: Vec<serde_json::Value> = run
        .out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "mode",
            "mode",
            "recording_started",
            "recording_paused",
            "recording_resumed",
            "recording_stopped"
        ],
        "{}",
        run.out
    );
    assert_eq!(events[0]["mode"], "CALL");
    assert!(events[2]["name"].as_str().unwrap().starts_with("PH"));
}
