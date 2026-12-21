//! Commands through a running agent, and `pocket agent` itself.

use std::time::Duration;

use pocket_voice_recorder::agent::socket::{SocketTransport, serve};
use pocket_voice_recorder::agent::{Agent, AgentConfig, AgentHandle};
use pocket_voice_recorder::sim::{SimLink, SimulatedPocket};
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::{DeviceState, Mode};
use tokio::time::sleep;

use super::record::recorded;
use super::{DATE, Env, NAME};

impl Env {
    /// The agent's socket: short, as Unix socket paths must be.
    fn with_agent_socket(mut self) -> Self {
        let socket = self.dir.path().join("a.sock");
        self.vars = self
            .vars
            .clone()
            .with("POCKET_AGENT_SOCKET", socket.to_string_lossy());
        self
    }

    fn socket(&self) -> std::path::PathBuf {
        self.dir.path().join("a.sock")
    }

    /// An agent like the menu bar app's, connected and serving its socket.
    async fn serving_agent(&self) -> AgentHandle<SimLink> {
        let mut config = AgentConfig::new(
            SimulatedPocket::ADDRESS,
            SimulatedPocket::KEY.parse().unwrap(),
            Store::new(self.output()),
            self.dir.path().join("live"),
        );
        config.lock_path = Some(self.vars.lock_path().unwrap());
        let (agent, handle) = Agent::new(self.pocket().clone(), config);
        tokio::spawn(agent.run());
        let server = handle.clone();
        let path = self.socket();
        tokio::spawn(async move { serve(server, &path).await });
        for _ in 0..500 {
            if SocketTransport::probe(self.socket()).await.is_some() {
                assert!(handle.wait_connected(Duration::from_secs(30)).await);
                return handle;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("the agent never answered");
    }
}

fn env() -> Env {
    Env::new().with_agent_socket()
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_go_through_a_running_agent() {
    let env = env();
    let _agent = env.serving_agent().await;
    let value = env.run(&["status", "--json"]).await.ok().json();
    assert_eq!(value["battery"], 80);
    assert_eq!(value["mode"], "CON");

    env.run(&["record", "start"]).await.ok();
    assert_eq!(env.pocket().device_state(), DeviceState::Recording);
    env.run(&["record", "pause"]).await.ok();
    env.run(&["record", "resume"]).await.ok();
    let run = env.run(&["record", "stop"]).await.ok();
    assert!(
        run.out.contains("The agent downloads it now"),
        "{}",
        run.out
    );
    assert!(env.pocket().is_connected(), "the agent keeps the device");
    assert!(
        !env.vars.lock_path().unwrap().exists()
            || pocket_voice_recorder::lock::DeviceLock::acquire(
                &env.vars.lock_path().unwrap(),
                "test"
            )
            .is_err(),
        "the agent holds the device lock"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_is_asked_and_told() {
    let env = env();
    let run = env.run(&["agent", "status"]).await.failed(1);
    assert!(run.err.contains("no agent is running"), "{}", run.err);

    let _agent = env.serving_agent().await;
    let value = env.run(&["agent", "status", "--json"]).await.ok().json();
    assert_eq!(value["link"]["state"], "connected", "{value:#}");
    let run = env.run(&["agent", "status"]).await.ok();
    assert!(run.out.contains("Link:      connected for"), "{}", run.out);

    env.run(&["agent", "sync"]).await.ok();
    env.run(&["agent", "release"]).await.ok();
    for _ in 0..500 {
        if !env.pocket().is_connected() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(!env.pocket().is_connected(), "let go");
    env.run(&["agent", "reconnect"]).await.ok();
    for _ in 0..500 {
        if env.pocket().is_connected() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(env.pocket().is_connected(), "back");

    let run = env.run(&["agent", "run"]).await.failed(1);
    assert!(run.err.contains("already running"), "{}", run.err);
}

#[tokio::test(flavor = "multi_thread")]
async fn listen_from_start_joins_the_agents_live_copy() {
    let env = env();
    let _agent = env.serving_agent().await;
    env.pocket().set_mode(Mode::Call);
    env.pocket().press_record();
    sleep(Duration::from_millis(1500)).await;
    let (name, _) = env.pocket().current_recording().unwrap();
    let out = env.dir.path().join("heard.mp3");
    let path = out.to_string_lossy().into_owned();
    let device = async {
        sleep(Duration::from_secs(3)).await;
        env.pocket().press_record();
    };
    let args = ["record", "listen", "--from-start", "-o", &path];
    let (run, ()) = tokio::join!(env.run(&args), device);
    let run = run.ok();
    let heard = std::fs::read(&out).unwrap();
    let whole = recorded(env.pocket(), &name);
    let differs = heard.iter().zip(&whole).position(|(a, b)| a != b);
    assert!(
        heard == whole,
        "the whole recording: heard {} of {} bytes, first difference at {differs:?}\n{}",
        heard.len(),
        whole.len(),
        run.err
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_needs_bluetooth_itself_moves_the_agent_aside() {
    let env = env();
    let _agent = env.serving_agent().await;
    let run = env.run(&["scan", "--timeout", "1"]).await.ok();
    assert!(run.err.contains("let go of the Pocket"), "{}", run.err);
}

#[test]
fn an_agent_follows_the_config_but_not_over_a_flag() {
    let env = env();
    let path = env.vars.config_path().unwrap();
    let write = |key: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!("[device]\naddress = \"A\"\nsession_key = \"{key}\"\n"),
        )
        .unwrap();
    };
    let source = |key: Option<&str>| {
        crate::credential_source(env.vars.clone(), path.clone(), None, key.map(Into::into))
    };
    let (follows, fixed) = (source(None), source(Some("FLAGKEY000000000")));
    write("FIRSTKEY00000000");
    assert_eq!(follows.read().unwrap().key.expose(), "FIRSTKEY00000000");
    write("OTHERKEY00000000");
    assert_eq!(follows.read().unwrap().key.expose(), "OTHERKEY00000000");
    assert_eq!(fixed.read().unwrap().key.expose(), "FLAGKEY000000000");
    std::fs::write(&path, "[device\n").unwrap();
    assert!(follows.read().is_none(), "a broken file changes nothing");
}

#[tokio::test(start_paused = true)]
async fn agent_run_downloads_and_reports_until_interrupted() {
    let mut env =
        Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 3)).with_agent_socket();
    env.sim.interrupt_after = Some(Duration::from_secs(120));
    let run = env.run(&["agent", "run", "--delete-after"]).await.ok();
    assert!(run.out.contains("connected"), "{}", run.out);
    assert!(run.out.contains(&format!("saved {NAME}")), "{}", run.out);
    assert!(run.err.contains("stopped"), "{}", run.err);
    assert!(
        env.pocket().recording_ids().is_empty(),
        "deleted once saved"
    );
    assert!(!env.pocket().is_connected(), "let go when stopped");
    assert!(!env.socket().exists(), "its socket goes with it");
    assert!(
        !run.out.contains("battery"),
        "answers are not news: {}",
        run.out
    );
}
