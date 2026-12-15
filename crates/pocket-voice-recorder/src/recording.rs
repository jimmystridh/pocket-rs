//! Recording from afar, and what the device reports on its own.
//!
//! Firmware 1.8 takes `APP&STA`, `APP&PAU`, `APP&RESU` and `APP&STO` to start, pause,
//! resume and stop a recording, and reports the same changes, made on the device or
//! from here, as messages of their own: `MCU&STA&<name>`, `MCU&PAU`, `MCU&RESU`,
//! `MCU&STO`, and `MCU&REC&<position>` when the side switch moves. A client that
//! connects while a recording runs is told `MCU&RT&<name>&<seconds>` after its key.
//! [`Pocket::events`] follows them.
//!
//! While a recording runs, a connected client subscribed to the audio characteristic is
//! sent the recording as it is made, byte for byte the file it becomes, pauses left
//! out. [`Pocket::live_audio`] receives it. The same characteristic carries downloads,
//! so nothing is downloaded while the device records.

use std::sync::Arc;

use tokio::sync::{broadcast, watch};

use crate::error::{Error, Result};
use crate::link::Link;
use crate::protocol::{Command, Message};
use crate::session::{Core, Mark, Pocket};
use crate::types::{DeviceState, Mode};

/// Something the device reported: a change it made or was asked to make.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceEvent {
    /// The side switch's position, when moved or when asked.
    Mode(Mode),
    /// A recording started and will be listed under `name`.
    RecordingStarted {
        /// Its name, e.g. `20261207222713` or `PH261207223227`.
        name: String,
    },
    /// A recording was already under way when this connection came up.
    RecordingInProgress {
        /// Its name.
        name: String,
        /// Seconds it had run.
        elapsed_s: u32,
    },
    /// The recording was paused.
    RecordingPaused,
    /// The recording was resumed.
    RecordingResumed,
    /// The recording stopped.
    RecordingStopped,
    /// The device's state, when asked.
    State(DeviceState),
    /// The battery level, when asked.
    Battery(u8),
    /// The access point came up.
    WifiUp,
    /// The access point went down.
    WifiDown,
    /// The device is shutting down.
    Shutdown,
}

impl DeviceEvent {
    /// The event a message reports, if it reports one.
    pub fn from_message(message: &Message) -> Option<Self> {
        Some(match message {
            Message::SwitchPosition(mode) => Self::Mode(mode.clone()),
            Message::RecordingStarted(name) => Self::RecordingStarted { name: name.clone() },
            Message::RecordingInProgress { name, elapsed_s } => Self::RecordingInProgress {
                name: name.clone(),
                elapsed_s: *elapsed_s,
            },
            Message::RecordingPaused => Self::RecordingPaused,
            Message::RecordingResumed => Self::RecordingResumed,
            Message::RecordingStopped => Self::RecordingStopped,
            Message::State(code) => Self::State(DeviceState::from(*code)),
            Message::Battery(percent) => Self::Battery(*percent),
            Message::WifiUp => Self::WifiUp,
            Message::WifiDown => Self::WifiDown,
            Message::Shutdown => Self::Shutdown,
            _ => return None,
        })
    }
}

/// The events of a connection, in order.
#[derive(Debug)]
pub struct Events<L: Link> {
    core: Arc<Core<L>>,
    next: Mark,
    changed: watch::Receiver<u64>,
}

impl<L: Link> Events<L> {
    /// The next event that has already arrived, without waiting.
    pub fn try_next(&mut self) -> Option<DeviceEvent> {
        while let Some((message, next)) = self.core.message_after(self.next) {
            self.next = next;
            if let Some(event) = DeviceEvent::from_message(&message) {
                return Some(event);
            }
        }
        None
    }

    /// The next event, or `None` once the connection is gone and every event before
    /// that has been read.
    pub async fn next(&mut self) -> Option<DeviceEvent> {
        loop {
            if let Some((message, next)) = self.core.message_after(self.next) {
                self.next = next;
                if let Some(event) = DeviceEvent::from_message(&message) {
                    return Some(event);
                }
                continue;
            }
            if !self.core.is_connected() {
                return None;
            }
            if self.changed.changed().await.is_err() {
                return None;
            }
        }
    }
}

/// Audio that arrives while the device records.
#[derive(Debug)]
pub struct LiveAudio {
    receiver: broadcast::Receiver<Vec<u8>>,
}

/// What [`LiveAudio::next`] gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePacket {
    /// The next notification's bytes.
    Audio(Vec<u8>),
    /// This many notifications were dropped because they were not read in time.
    Missed(u64),
}

impl LiveAudio {
    /// The next packet that has already arrived, without waiting. The device's replies
    /// and its audio arrive in order, so once an event has been read, every packet sent
    /// before it is here; and nothing that arrives after [`DeviceEvent::RecordingStopped`]
    /// is live, so after reading it, this gives the rest of the recording and then `None`.
    pub fn try_next(&mut self) -> Option<LivePacket> {
        match self.receiver.try_recv() {
            Ok(bytes) => Some(LivePacket::Audio(bytes)),
            Err(broadcast::error::TryRecvError::Lagged(missed)) => Some(LivePacket::Missed(missed)),
            Err(_) => None,
        }
    }

    /// The next packet, or `None` once the connection is gone.
    pub async fn next(&mut self) -> Option<LivePacket> {
        match self.receiver.recv().await {
            Ok(bytes) => Some(LivePacket::Audio(bytes)),
            Err(broadcast::error::RecvError::Lagged(missed)) => Some(LivePacket::Missed(missed)),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}

/// A recording started from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedRecording {
    /// The name it will be listed under.
    pub name: String,
    /// The side switch's position, which decides the name's form, if it was reported.
    pub mode: Option<Mode>,
}

/// What became of a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The recording stopped.
    Stopped,
    /// Nothing was recording.
    NotRecording,
}

impl<L: Link> Pocket<L> {
    /// The events from now on.
    pub fn events(&self) -> Events<L> {
        self.events_since(self.mark())
    }

    /// The events that arrived after `mark`, then those to come.
    pub fn events_since(&self, mark: Mark) -> Events<L> {
        Events {
            core: Arc::clone(&self.core),
            next: mark,
            changed: self.core.mailbox.subscribe(),
        }
    }

    /// Subscribes to the audio characteristic for good, and receives what a recording
    /// streams from now on. Downloads still work; they take the audio while they run.
    pub async fn live_audio(&self) -> Result<LiveAudio> {
        let receiver = self.core.mailbox.listen().ok_or(Error::Disconnected)?;
        self.core.mailbox.keep_audio();
        self.core
            .link()
            .set_audio_subscription(true)
            .await
            .map_err(Error::from)?;
        Ok(LiveAudio { receiver })
    }

    /// The side switch's position.
    pub async fn mode(&self) -> Result<Mode> {
        self.core
            .query(&Command::SwitchPosition, |m| match m {
                Message::SwitchPosition(mode) => Some(mode.clone()),
                _ => None,
            })
            .await
    }

    /// Starts a recording in the side switch's mode, and waits for its name.
    pub async fn start_recording(&self) -> Result<StartedRecording> {
        let state = self.state().await?;
        if state.is_recording() {
            return Err(Error::WrongState {
                action: "start a recording".into(),
                state,
            });
        }
        let mut mode = None;
        let name = self
            .core
            .query(&Command::StartRecording, |m| match m {
                Message::SwitchPosition(position) => {
                    mode = Some(position.clone());
                    None
                }
                Message::RecordingStarted(name) => Some(name.clone()),
                _ => None,
            })
            .await?;
        Ok(StartedRecording { name, mode })
    }

    /// Pauses the recording.
    pub async fn pause_recording(&self) -> Result<()> {
        self.change(
            Command::PauseRecording,
            "pause",
            DeviceState::Recording,
            |m| matches!(m, Message::RecordingPaused),
        )
        .await
    }

    /// Resumes the paused recording.
    pub async fn resume_recording(&self) -> Result<()> {
        self.change(
            Command::ResumeRecording,
            "resume",
            DeviceState::Paused,
            |m| matches!(m, Message::RecordingResumed),
        )
        .await
    }

    /// Stops the recording, paused or not, and waits until it has.
    pub async fn stop_recording(&self) -> Result<StopOutcome> {
        if !self.state().await?.is_recording() {
            return Ok(StopOutcome::NotRecording);
        }
        self.core
            .query(&Command::StopRecording, |m| {
                matches!(m, Message::RecordingStopped).then_some(())
            })
            .await?;
        Ok(StopOutcome::Stopped)
    }

    async fn change(
        &self,
        command: Command,
        action: &str,
        needs: DeviceState,
        done: impl Fn(&Message) -> bool,
    ) -> Result<()> {
        let state = self.state().await?;
        if state != needs {
            return Err(Error::WrongState {
                action: format!("{action} a recording"),
                state,
            });
        }
        self.core.query(&command, |m| done(m).then_some(())).await
    }

    /// Fails if a recording is under way: it streams on the audio characteristic that a
    /// transfer needs. Asks the device unless its events have already said.
    pub(crate) async fn ensure_not_recording(&self, action: &str) -> Result<()> {
        let state = match self.core.mailbox.recording() {
            Some(state) => state,
            None => match self.state().await {
                Ok(state) => state,
                // A device that does not say is not known to be recording.
                Err(Error::NoReply { .. }) => return Ok(()),
                Err(error) => return Err(error),
            },
        };
        if state.is_recording() {
            return Err(Error::WrongState {
                action: action.to_owned(),
                state,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::sim::{SimLink, SimulatedPocket};
    use crate::types::{Recording, RecordingId, SessionKey};

    async fn pocket(sim: &SimulatedPocket) -> Pocket<SimLink> {
        let key: SessionKey = SimulatedPocket::KEY.parse().unwrap();
        Pocket::connect(sim, SimulatedPocket::ADDRESS, &key)
            .await
            .unwrap()
    }

    async fn next(events: &mut Events<SimLink>) -> DeviceEvent {
        tokio::time::timeout(Duration::from_secs(10), events.next())
            .await
            .expect("an event in time")
            .expect("still connected")
    }

    /// Everything the live stream carries until the recording stops.
    async fn drain(live: &mut LiveAudio, until: Duration) -> Vec<u8> {
        let mut bytes = Vec::new();
        let _ = tokio::time::timeout(until, async {
            while let Some(packet) = live.next().await {
                match packet {
                    LivePacket::Audio(audio) => bytes.extend(audio),
                    LivePacket::Missed(n) => panic!("missed {n} packets"),
                }
            }
        })
        .await;
        bytes
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_is_started_paused_resumed_and_stopped_from_here() {
        let sim = SimulatedPocket::new();
        sim.set_clock("2026-12-07T22:33:52Z".parse().unwrap());
        sim.set_mode(Mode::Call);
        let pocket = pocket(&sim).await;
        let mut events = pocket.events();

        let started = pocket.start_recording().await.unwrap();
        assert_eq!(started.name, "PH261207223352");
        assert_eq!(started.mode, Some(Mode::Call));
        assert_eq!(
            next(&mut events).await,
            DeviceEvent::State(DeviceState::Idle)
        );
        assert_eq!(next(&mut events).await, DeviceEvent::Mode(Mode::Call));
        assert_eq!(
            next(&mut events).await,
            DeviceEvent::RecordingStarted {
                name: started.name.clone()
            }
        );
        assert_eq!(pocket.state().await.unwrap(), DeviceState::Recording);

        tokio::time::sleep(Duration::from_secs(2)).await;
        pocket.pause_recording().await.unwrap();
        assert_eq!(pocket.state().await.unwrap(), DeviceState::Paused);
        let paused_at = sim.current_recording().unwrap().1.len();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(
            sim.current_recording().unwrap().1.len(),
            paused_at,
            "nothing is recorded while paused"
        );
        pocket.resume_recording().await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(pocket.stop_recording().await.unwrap(), StopOutcome::Stopped);
        assert_eq!(sim.device_state(), DeviceState::Idle);
        assert_eq!(sim.recording_ids(), ["2026-12-07/PH261207223352"]);
        assert_eq!(
            pocket.stop_recording().await.unwrap(),
            StopOutcome::NotRecording
        );
        assert_eq!(
            sim.commands().iter().filter(|c| *c == "APP&STO").count(),
            1,
            "a stop with nothing to stop is not sent"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn commands_that_do_not_fit_the_state_are_refused() {
        let sim = SimulatedPocket::new();
        let pocket = pocket(&sim).await;
        assert!(matches!(
            pocket.pause_recording().await,
            Err(Error::WrongState {
                state: DeviceState::Idle,
                ..
            })
        ));
        pocket.start_recording().await.unwrap();
        assert!(matches!(
            pocket.start_recording().await,
            Err(Error::WrongState {
                state: DeviceState::Recording,
                ..
            })
        ));
        assert!(matches!(
            pocket.resume_recording().await,
            Err(Error::WrongState {
                state: DeviceState::Recording,
                ..
            })
        ));
        let error = pocket
            .pause_recording()
            .await
            .and(pocket.pause_recording().await);
        assert_eq!(
            error.unwrap_err().to_string(),
            "cannot pause a recording while the Pocket is paused"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_live_stream_is_the_recording_byte_for_byte() {
        let sim = SimulatedPocket::new();
        let pocket = pocket(&sim).await;
        let mut live = pocket.live_audio().await.unwrap();
        let mut events = pocket.events();

        sim.press_record();
        let DeviceEvent::Mode(Mode::Conversation) = next(&mut events).await else {
            panic!("the switch first");
        };
        let DeviceEvent::RecordingStarted { name } = next(&mut events).await else {
            panic!("then the start");
        };
        tokio::time::sleep(Duration::from_secs(3)).await;
        sim.press_pause();
        assert_eq!(next(&mut events).await, DeviceEvent::RecordingPaused);
        tokio::time::sleep(Duration::from_secs(2)).await;
        sim.press_pause();
        assert_eq!(next(&mut events).await, DeviceEvent::RecordingResumed);
        tokio::time::sleep(Duration::from_secs(2)).await;
        sim.press_record();
        assert_eq!(next(&mut events).await, DeviceEvent::RecordingStopped);

        let streamed = drain(&mut live, Duration::from_millis(100)).await;
        let id = format!("2026-12-07/{name}");
        assert_eq!(sim.recording_ids(), [id]);
        let saved = sim.recording("2026-12-07", &name).unwrap();
        assert!(saved.len() > 4 * 4000, "{} bytes", saved.len());
        assert_eq!(streamed, saved);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_made_mid_recording_is_told_and_streams_from_then_on() {
        let sim = SimulatedPocket::new();
        sim.press_record();
        tokio::time::sleep(Duration::from_millis(28_500)).await;

        let connection = crate::Connection::open(&sim, SimulatedPocket::ADDRESS)
            .await
            .unwrap();
        let key: SessionKey = SimulatedPocket::KEY.parse().unwrap();
        let pocket = connection.authenticate(&key).await.unwrap();
        let mut events = pocket.events_since(crate::session::Mark::START);
        assert_eq!(
            next(&mut events).await,
            DeviceEvent::RecordingInProgress {
                name: "20261207120000".into(),
                elapsed_s: 28
            }
        );
        let recording = Recording::new(
            RecordingId::parse("2026-12-07", "20261207120000").unwrap(),
            28,
        );
        let error = pocket.download_ble(&recording, |_| {}).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "cannot download while the Pocket is recording"
        );
        assert!(!sim.commands().iter().any(|c| c.starts_with("APP&U&")));
    }

    #[tokio::test(start_paused = true)]
    async fn events_end_with_the_connection_and_the_live_stream_too() {
        let sim = SimulatedPocket::new();
        let pocket = pocket(&sim).await;
        let mut events = pocket.events();
        let mut live = pocket.live_audio().await.unwrap();
        sim.set_mode(Mode::Call);
        assert_eq!(next(&mut events).await, DeviceEvent::Mode(Mode::Call));
        assert_eq!(pocket.mode().await.unwrap(), Mode::Call);
        sim.drop_link();
        assert_eq!(events.next().await, Some(DeviceEvent::Mode(Mode::Call)));
        assert_eq!(events.next().await, None);
        assert_eq!(live.next().await, None);
    }
}
