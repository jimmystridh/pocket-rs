//! config.

use pocket_voice_recorder::sim::SimulatedPocket;

use super::Env;

#[tokio::test]
async fn show_hides_the_session_key() {
    let env = Env::new();
    let run = env.run(&["config"]).await.ok();
    assert!(
        run.out.contains("device.session_key = ...6789"),
        "{}",
        run.out
    );
    assert!(!run.out.contains(SimulatedPocket::KEY));
    let value = env.run(&["config", "show", "--json"]).await.ok().json();
    assert_eq!(value["values"]["device.session_key"], true);
    assert_eq!(value["values"]["device.address"], SimulatedPocket::ADDRESS);
}

#[tokio::test]
async fn set_get_and_unset() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.run(&["config", "set", "device.address", "AA:BB"])
        .await
        .ok();
    let run = env.run(&["config", "get", "device.address"]).await.ok();
    assert_eq!(run.out.trim(), "AA:BB");
    env.run(&["config", "unset", "device.address"]).await.ok();
    env.run(&["config", "get", "device.address"])
        .await
        .failed(1);
}

#[tokio::test]
async fn set_checks_the_value() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.run(&["config", "set", "device.session_key", "bad&key"])
        .await
        .failed(1);
    env.run(&["config", "set", "wifi.backend", "carrier-pigeon"])
        .await
        .failed(1);
    env.run(&["config", "set", "output.layout", "by-month"])
        .await
        .failed(1);
    env.run(&["config", "set", "no.such", "x"]).await.failed(1);
    assert!(!env.config_path().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn the_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::unconfigured(SimulatedPocket::new());
    env.run(&["config", "set", "device.address", "AA:BB"])
        .await
        .ok();
    let mode = std::fs::metadata(env.config_path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn edits_keep_comments_and_other_settings() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.write_config("# mine\n[device]\naddress = \"AA\" # the recorder\n\n[other]\nkeep = 1\n");
    env.run(&["config", "set", "device.address", "BB"])
        .await
        .ok();
    let text = env.config();
    assert!(
        text.contains("# mine") && text.contains("keep = 1"),
        "{text}"
    );
    assert!(text.contains("address = \"BB\""), "{text}");
}

#[tokio::test]
async fn path_names_the_file_and_honours_pocket_config() {
    let mut env = Env::unconfigured(SimulatedPocket::new());
    let run = env.run(&["config", "path"]).await.ok();
    assert_eq!(run.out.trim(), env.config_path().display().to_string());

    let elsewhere = env.dir.path().join("elsewhere.toml");
    env.vars = env
        .vars
        .clone()
        .with("POCKET_CONFIG", elsewhere.to_string_lossy());
    let run = env.run(&["config", "path"]).await.ok();
    assert_eq!(run.out.trim(), elsewhere.display().to_string());
    let run = env
        .run(&["--config", "/x/y.toml", "config", "path"])
        .await
        .ok();
    assert_eq!(run.out.trim(), "/x/y.toml");
}

#[tokio::test]
async fn a_broken_config_is_reported() {
    let env = Env::unconfigured(SimulatedPocket::new());
    env.write_config("[device\n");
    let run = env.run(&["status"]).await.failed(1);
    assert!(
        run.err.contains(&env.config_path().display().to_string()),
        "{}",
        run.err
    );
}

#[test]
fn other_front_ends_read_the_same_configuration() {
    let env = Env::with(SimulatedPocket::new());
    let configured = crate::configured(&env.vars).unwrap();
    assert_eq!(configured.address, SimulatedPocket::ADDRESS);
    assert_eq!(configured.key.expose(), SimulatedPocket::KEY);
    assert_eq!(configured.store.root(), env.output());
    assert_eq!(configured.config_path, env.config_path());

    let unconfigured = Env::unconfigured(SimulatedPocket::new());
    let error = crate::configured(&unconfigured.vars).unwrap_err();
    assert!(error.to_string().contains("pocket setup"), "{error}");
}
