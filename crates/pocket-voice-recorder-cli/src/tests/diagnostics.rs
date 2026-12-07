//! explore, sniff, probe.

use pocket_voice_recorder::sim::SimulatedPocket;

use super::Env;

#[tokio::test(start_paused = true)]
async fn explore_lists_services_and_reads_values() {
    let env = Env::new();
    let run = env.run(&["explore"]).await.ok();
    assert!(run.out.contains("(Pocket)"), "{}", run.out);
    assert!(
        run.out
            .contains("(Pocket audio) [N]  << possible audio stream"),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("value: \"PKT01_GREY_SIM00001\""),
        "{}",
        run.out
    );
    assert!(run.out.contains("value: 80%"), "{}", run.out);

    let value = env.run(&["explore", "--json"]).await.ok().json();
    let pocket = value["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Pocket")
        .unwrap();
    assert_eq!(pocket["characteristics"].as_array().unwrap().len(), 3);
    assert_eq!(
        pocket["characteristics"][2]["properties"],
        serde_json::json!(["write-without-response", "notify"])
    );
}

#[tokio::test(start_paused = true)]
async fn explore_needs_an_address() {
    let env = Env::unconfigured(SimulatedPocket::new());
    let run = env.run(&["explore"]).await.failed(1);
    assert!(run.err.contains("pocket scan"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn sniff_reports_silence() {
    let env = Env::new();
    let run = env.run(&["sniff", "--duration", "2", "--json"]).await.ok();
    let value = run.json();
    assert_eq!(value["seconds"], 2.0);
    assert_eq!(value["subscribed"].as_array().unwrap().len(), 3);
    assert_eq!(value["disconnected"], false);
    assert!(run.out.contains("\"streams\": []"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn sniff_with_uart_rx_loses_the_connection() {
    let env = Env::new();
    let run = env.run(&["sniff", "--duration", "5", "--uart"]).await.ok();
    assert!(run.err.contains("dropped the connection"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn probe_authenticates_and_asks_for_the_battery() {
    let env = Env::new();
    let run = env.run(&["probe", "--json"]).await.ok();
    let value = run.json();
    let response = &value["writes"][0]["responses"][0];
    assert!(
        response["text"].as_str().unwrap().starts_with("MCU&BAT&80"),
        "{value}"
    );
    assert_eq!(value["writes"][0]["sent"], "41505026424154");
}

#[tokio::test(start_paused = true)]
async fn probe_without_the_key_hears_nothing() {
    let env = Env::new();
    let run = env
        .run(&[
            "probe",
            "--no-auth",
            "--data",
            "0x415050264241 54",
            "--wait",
            "1",
        ])
        .await
        .ok();
    assert!(run.out.contains("... silence"), "{}", run.out);
    assert!(run.out.contains("0 of 1 write(s) got an answer."));
}

#[tokio::test(start_paused = true)]
async fn probe_names_the_writable_characteristics() {
    let env = Env::new();
    let run = env.run(&["probe", "--char", "2A19"]).await.failed(1);
    assert!(run.err.contains("001120A3"), "{}", run.err);
    env.run(&["probe", "--char", "001120a2", "--wait", "1"])
        .await
        .ok();
}

#[tokio::test(start_paused = true)]
async fn probe_sweep_tries_every_payload_on_every_writable_characteristic() {
    let env = Env::new();
    let value = env
        .run(&["probe", "--sweep", "--no-auth", "--wait", "0.5", "--json"])
        .await
        .ok()
        .json();
    let writes = value["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 3 * 16);
}

#[tokio::test(start_paused = true)]
async fn a_refused_key_stops_the_probe() {
    let env = Env::with(SimulatedPocket::new().with_key("OTHERKEY12345678"));
    let run = env.run(&["probe"]).await.failed(1);
    assert!(
        run.err.contains("did not accept the session key"),
        "{}",
        run.err
    );
}
