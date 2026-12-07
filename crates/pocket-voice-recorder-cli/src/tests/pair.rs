//! pair: upstream's `test_pair.py`, as far as it is about the command.

use std::time::Duration;

use pocket_voice_recorder::Advertisement;
use pocket_voice_recorder::sim::SimulatedPocket;

use super::{Env, NONE, No, Yes};

fn reset() -> SimulatedPocket {
    SimulatedPocket::new().reset()
}

fn configured_key(env: &Env) -> Option<String> {
    let doc: toml_edit::DocumentMut = env.config().parse().ok()?;
    doc.get("device")?
        .get("session_key")?
        .as_str()
        .map(str::to_owned)
}

fn backups(env: &Env) -> Vec<std::path::PathBuf> {
    let dir = env.config_path().parent().unwrap().to_owned();
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(".bak"))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

#[tokio::test(start_paused = true)]
async fn pairs_a_reset_device_with_a_new_key_and_saves_it() {
    let env = Env::unconfigured(reset());
    let run = env.run(&["pair"]).await.ok();
    assert!(run.out.contains("Found PKT01_GREY_SIM00001"), "{}", run.out);
    assert!(run.out.contains("Paired"), "{}", run.out);
    assert!(run.out.contains("Battery: 80%"));
    let key = configured_key(&env).unwrap();
    assert_eq!(key.len(), 16);
    assert!(key.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_eq!(env.pocket().key().as_deref(), Some(key.as_str()));
    assert!(env.pocket().clock().is_some(), "the check sets the clock");
    assert!(env.config().contains(SimulatedPocket::ADDRESS));
}

#[tokio::test(start_paused = true)]
async fn uses_a_given_key() {
    let env = Env::unconfigured(reset());
    env.run(&[
        "pair",
        "--new-key",
        "ABCDEFGH12345678",
        "--address",
        SimulatedPocket::ADDRESS,
    ])
    .await
    .ok();
    assert_eq!(env.pocket().key().as_deref(), Some("ABCDEFGH12345678"));
    assert_eq!(configured_key(&env).as_deref(), Some("ABCDEFGH12345678"));
}

#[tokio::test(start_paused = true)]
async fn rejects_a_malformed_key_before_connecting() {
    let env = Env::unconfigured(reset());
    let run = env.run(&["pair", "--new-key", "short"]).await.failed(1);
    assert!(run.err.contains("16 letters and digits"), "{}", run.err);
    assert_eq!(env.pocket().commands(), NONE);
    assert!(!env.config_path().exists());
}

#[tokio::test(start_paused = true)]
async fn a_device_that_already_has_a_key_is_left_alone() {
    let env = Env::new();
    let before = env.config();
    let run = env.run(&["pair", "--yes"]).await.failed(1);
    assert!(run.err.contains("already has a session key"), "{}", run.err);
    assert_eq!(env.config(), before, "the config is restored");
    assert!(backups(&env).is_empty(), "the backup goes with the restore");
    assert_eq!(env.pocket().key().as_deref(), Some(SimulatedPocket::KEY));
}

#[tokio::test(start_paused = true)]
async fn no_answer_keeps_the_new_key() {
    let env = Env::unconfigured(reset());
    env.pocket().faults(|f| f.silent_logins = 1);
    let run = env.run(&["pair"]).await.failed(1);
    assert!(run.err.contains("did not answer"), "{}", run.err);
    assert!(configured_key(&env).is_some());
}

#[tokio::test(start_paused = true)]
async fn replacing_a_configured_device_asks_first() {
    let env = Env::new();
    let before = env.config();
    let run = env.answering(&["pair"], [No]).await.failed(1);
    assert!(
        run.asked[0].contains("replaces the configured device"),
        "{:?}",
        run.asked
    );
    assert!(run.asked[0].contains("and its session key"));
    assert_eq!(env.config(), before);
    assert_eq!(env.pocket().commands(), NONE);
}

#[tokio::test(start_paused = true)]
async fn a_configured_address_without_a_key_asks_first() {
    let env = Env::unconfigured(reset());
    env.write_config("[device]\naddress = \"OLD\"\n");
    let run = env.answering(&["pair"], [Yes]).await.ok();
    assert!(run.asked[0].contains("(OLD)") && !run.asked[0].contains("session key"));
}

#[tokio::test(start_paused = true)]
async fn the_previous_config_is_backed_up_when_the_new_key_stays() {
    let env = Env::unconfigured(reset());
    env.write_config("[device]\naddress = \"OLD\"\nsession_key = \"OLDKEY0123456789\"\n");
    let run = env.run(&["pair", "--yes"]).await.ok();
    let backups = backups(&env);
    assert_eq!(backups.len(), 1);
    assert!(
        std::fs::read_to_string(&backups[0])
            .unwrap()
            .contains("OLDKEY0123456789")
    );
    assert!(
        run.out.contains(&backups[0].display().to_string()),
        "{}",
        run.out
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&backups[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test(start_paused = true)]
async fn each_run_keeps_its_own_backup() {
    let env = Env::unconfigured(reset());
    env.write_config("[device]\naddress = \"OLD\"\n");
    env.run(&["pair", "--yes"]).await.ok();
    // The device is reset again, and paired again within the same second.
    let env = Env {
        sim: super::Sim::new(reset()),
        ..env
    };
    env.run(&["pair", "--yes"]).await.ok();
    assert_eq!(backups(&env).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_refused_reconnect_is_a_failed_pairing() {
    let env = Env::unconfigured(reset());
    // Another app pairs the device between the two connections.
    let pocket = env.pocket().clone();
    let run = tokio::join!(
        env.run(&[
            "pair",
            "--new-key",
            "ABCDEFGH12345678",
            "--address",
            SimulatedPocket::ADDRESS,
        ]),
        async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            pocket.set_key("ZZZZZZZZ99999999");
        }
    )
    .0;
    let run = run.failed(1);
    assert!(
        run.err.contains("refused the new key when reconnecting"),
        "{}",
        run.err
    );
    assert_eq!(configured_key(&env).as_deref(), Some("ABCDEFGH12345678"));
}

#[tokio::test(start_paused = true)]
async fn no_pocket_in_range() {
    let env = Env::unconfigured(reset());
    env.pocket().set_advertising(false);
    let run = env.run(&["pair"]).await.failed(1);
    assert!(run.err.contains("no Pocket found"), "{}", run.err);
    assert!(!env.config_path().exists());
}

#[tokio::test(start_paused = true)]
async fn a_failed_connection_restores_the_config() {
    let env = Env::unconfigured(reset());
    env.write_config("[device]\naddress = \"OLD\"\n");
    let before = env.config();
    env.pocket().faults(|f| f.failed_connects = 1);
    let run = env
        .run(&["pair", "--yes", "--address", SimulatedPocket::ADDRESS])
        .await
        .failed(1);
    assert!(run.err.contains("config is unchanged"), "{}", run.err);
    assert_eq!(env.config(), before);
    assert_eq!(backups(&env), NONE);
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_before_the_key_is_sent_restores_the_config() {
    let mut env = Env::unconfigured(reset());
    env.pocket()
        .faults(|f| f.connect_delay = Duration::from_secs(2));
    env.sim.interrupt_after = Some(Duration::from_secs(1));
    env.run(&["pair", "--address", SimulatedPocket::ADDRESS])
        .await
        .failed(130);
    assert!(!env.config_path().exists());
    assert_eq!(env.pocket().key(), None);
}

#[tokio::test(start_paused = true)]
async fn the_key_is_saved_before_it_is_sent() {
    let mut env = Env::unconfigured(reset());
    // The device takes the key at once and drops the link a second later; stop then.
    env.sim.interrupt_after = Some(Duration::from_millis(500));
    env.run(&[
        "pair",
        "--address",
        SimulatedPocket::ADDRESS,
        "--new-key",
        "NEWKEY0123456789",
    ])
    .await
    .failed(130);
    assert_eq!(env.pocket().key().as_deref(), Some("NEWKEY0123456789"));
    assert_eq!(configured_key(&env).as_deref(), Some("NEWKEY0123456789"));
}

#[tokio::test(start_paused = true)]
async fn several_pockets_in_range_need_an_address() {
    let other = Advertisement {
        address: "11111111-2222-3333-4444-555555555555".to_owned(),
        name: Some("PKT01_BLUE_OTHER001".to_owned()),
        rssi: Some(-70),
    };
    let env = Env::unconfigured(reset().with_neighbour(other.clone()));
    let run = env.run(&["pair"]).await.failed(1);
    assert!(run.err.contains("several Pockets"), "{}", run.err);
    assert!(run.err.contains(SimulatedPocket::ADDRESS), "{}", run.err);
    assert!(run.err.contains(&other.address), "{}", run.err);
    assert_eq!(env.pocket().commands(), NONE);
    assert_eq!(env.pocket().key(), None);
    assert!(!env.config_path().exists());
}
