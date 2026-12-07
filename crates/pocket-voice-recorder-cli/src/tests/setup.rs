//! setup.

use pocket_voice_recorder::sim::SimulatedPocket;

use super::{Env, Text, Yes};

#[tokio::test(start_paused = true)]
async fn setup_finds_the_device_and_saves_the_answers() {
    let env = Env::unconfigured(SimulatedPocket::new());
    let run = env
        .answering(
            &["setup"],
            [
                Text(String::new()),
                Text(SimulatedPocket::KEY.into()),
                Text("~/Recordings".into()),
                Yes,
            ],
        )
        .await
        .ok();
    assert!(run.out.contains("Found PKT01_GREY_SIM00001"), "{}", run.out);
    assert!(run.err.contains("Connected. Battery: 80%"), "{}", run.err);
    let config = env.config();
    assert!(config.contains(SimulatedPocket::ADDRESS), "{config}");
    assert!(config.contains(SimulatedPocket::KEY));
    assert!(config.contains("directory = \"~/Recordings\""));
}

#[tokio::test(start_paused = true)]
async fn setup_keeps_what_is_there_and_says_when_a_key_is_missing() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.write_config("[device]\naddress = \"KEEP-ME\"\n\n[other]\nx = 1\n");
    env.pocket().set_advertising(false);
    let run = env
        .answering(
            &["setup"],
            [
                Text(String::new()),
                Text(String::new()),
                Text(String::new()),
            ],
        )
        .await
        .ok();
    assert!(run.err.contains("no session key configured"), "{}", run.err);
    let config = env.config();
    assert!(
        config.contains("KEEP-ME") && config.contains("x = 1"),
        "{config}"
    );
}

#[tokio::test]
async fn setup_has_no_json_output() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.run(&["setup", "--json"]).await.failed(1);
}
