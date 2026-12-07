//! The simulated device's recorder: started, paused, resumed and stopped from the app
//! or the device's own buttons, streaming each frame live to a subscribed client as it
//! is recorded, as firmware 1.8 does.

use std::time::Duration;

use jiff::Timestamp;
use tokio::time::Instant;

use super::{SimRecording, SimulatedPocket, State};
use crate::protocol::{BYTES_PER_SECOND, MP3_FRAME_HEADER};
use crate::types::{DeviceState, Mode};

/// One frame of a Pocket recording, 144 bytes: 36 ms of audio at 4000 bytes a second.
const FRAME_LEN: usize = 144;
const FRAME_INTERVAL: Duration = Duration::from_millis(36);

/// The clock a new simulator starts with, until `APP&T&` sets it.
const DEFAULT_CLOCK: &str = "2026-12-07T12:00:00Z";

/// A recording under way.
#[derive(Debug)]
pub(super) struct Recorder {
    id: u64,
    pub(super) name: String,
    pub(super) data: Vec<u8>,
    pub(super) paused: bool,
    seed: u32,
}

impl Recorder {
    fn next_frame(&mut self) -> Vec<u8> {
        let mut frame = MP3_FRAME_HEADER.to_vec();
        while frame.len() < FRAME_LEN {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            frame.push((self.seed % 255) as u8);
        }
        frame
    }

    /// Whole seconds recorded, which is also how the listing gives its duration.
    fn seconds(&self) -> u32 {
        u32::try_from(self.data.len() as u64 / BYTES_PER_SECOND).unwrap_or(u32::MAX)
    }
}

/// The device clock: what `APP&T&` set, moving on with tokio's clock.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    set_to: Timestamp,
    set_at: Instant,
}

impl Clock {
    pub(super) fn new(set_to: Timestamp) -> Self {
        Self {
            set_to,
            set_at: Instant::now(),
        }
    }

    pub(super) fn now(self) -> Timestamp {
        let elapsed = Instant::now().saturating_duration_since(self.set_at);
        self.set_to.checked_add(elapsed).unwrap_or(self.set_to)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK.parse().expect("a valid timestamp"))
    }
}

/// The name a recording started at `at` gets in `mode`.
fn name_for(mode: &Mode, at: Timestamp) -> String {
    let utc = at.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    match mode {
        Mode::Call => format!("PH{}", utc.strftime("%y%m%d%H%M%S")),
        _ => utc.strftime("%Y%m%d%H%M%S").to_string(),
    }
}

/// The date folder a recording's name puts it in.
fn date_of(name: &str) -> String {
    let digits = match name.strip_prefix("PH") {
        Some(short) => format!("20{short}"),
        None => name.to_owned(),
    };
    format!("{}-{}-{}", &digits[0..4], &digits[4..6], &digits[6..8])
}

impl State {
    /// A message the device sends on its own, to an authenticated client only.
    pub(super) fn notify(&self, text: &str) {
        if self.conn.as_ref().is_some_and(|c| c.authenticated) {
            self.reply(text);
        }
    }

    pub(super) fn device_state(&self) -> DeviceState {
        match &self.recorder {
            None => DeviceState::Idle,
            Some(r) if r.paused => DeviceState::Paused,
            Some(_) => DeviceState::Recording,
        }
    }

    /// `RT&<name>&<seconds>`, for a client that logs in while a recording runs.
    pub(super) fn announce_recording(&self) {
        if let Some(recorder) = &self.recorder {
            self.notify(&format!(
                "MCU&RT&{}&{:05}",
                recorder.name,
                recorder.seconds()
            ));
        }
    }
}

impl SimulatedPocket {
    /// Starts a recording, as `APP&STA` or the device's button does. Does nothing if one
    /// is already under way.
    pub(super) fn start_recording(&self, state: &mut State) {
        if state.recorder.is_some() {
            return;
        }
        let id = state.next_id();
        let name = name_for(&state.mode, state.device_clock.now());
        state.recorder = Some(Recorder {
            id,
            name: name.clone(),
            data: Vec::new(),
            paused: false,
            seed: 0x2545_f491 ^ u32::try_from(id).unwrap_or(0),
        });
        state.notify(&format!("MCU&REC&{}", state.mode.code()));
        state.notify(&format!("MCU&STA&{name}"));
        let sim = self.clone();
        tokio::spawn(async move { sim.record(id).await });
    }

    async fn record(&self, id: u64) {
        let mut next = Instant::now() + FRAME_INTERVAL;
        loop {
            tokio::time::sleep_until(next).await;
            next += FRAME_INTERVAL;
            let mut state = self.state();
            let streams = state
                .conn
                .as_ref()
                .is_some_and(|c| c.authenticated && c.audio_subscribed)
                && state.transfer.is_none();
            let Some(recorder) = state.recorder.as_mut().filter(|r| r.id == id) else {
                return;
            };
            if recorder.paused {
                continue;
            }
            let frame = recorder.next_frame();
            recorder.data.extend_from_slice(&frame);
            if streams {
                state.audio(frame);
            }
        }
    }

    pub(super) fn pause_recording(state: &mut State) {
        if let Some(recorder) = state.recorder.as_mut().filter(|r| !r.paused) {
            recorder.paused = true;
            state.notify("MCU&PAU");
        }
    }

    pub(super) fn resume_recording(state: &mut State) {
        if let Some(recorder) = state.recorder.as_mut().filter(|r| r.paused) {
            recorder.paused = false;
            state.notify("MCU&RESU");
        }
    }

    /// Stops and keeps the recording. Nothing answers a stop when idle.
    pub(super) fn stop_recording(state: &mut State) {
        if let Some(recorder) = state.recorder.take() {
            let duration_s = recorder.seconds();
            state.recordings.insert(
                (date_of(&recorder.name), recorder.name),
                SimRecording {
                    data: recorder.data,
                    duration_s,
                },
            );
            state.notify("MCU&STO");
        }
    }

    /// Presses the record button: starts a recording, or stops the one under way.
    pub fn press_record(&self) {
        let mut state = self.state();
        if state.recorder.is_some() {
            Self::stop_recording(&mut state);
        } else {
            self.start_recording(&mut state);
        }
    }

    /// Presses the pause button: pauses the recording, or resumes it.
    pub fn press_pause(&self) {
        let mut state = self.state();
        if state.recorder.as_ref().is_some_and(|r| r.paused) {
            Self::resume_recording(&mut state);
        } else {
            Self::pause_recording(&mut state);
        }
    }

    /// Moves the side switch, which the device reports as `MCU&REC&<position>`.
    pub fn set_mode(&self, mode: Mode) {
        let mut state = self.state();
        state.notify(&format!("MCU&REC&{}", mode.code()));
        state.mode = mode;
    }

    /// Sets the device clock, as `APP&T&` would, without a command.
    pub fn set_clock(&self, now: Timestamp) {
        self.state().device_clock = Clock::new(now);
    }

    /// What the device is doing.
    pub fn device_state(&self) -> DeviceState {
        self.state().device_state()
    }

    /// The name of the recording under way and the bytes recorded so far.
    pub fn current_recording(&self) -> Option<(String, Vec<u8>)> {
        self.state()
            .recorder
            .as_ref()
            .map(|r| (r.name.clone(), r.data.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_switch_and_the_clock() {
        let at: Timestamp = "2026-12-07T22:32:27Z".parse().unwrap();
        assert_eq!(name_for(&Mode::Conversation, at), "20261207223227");
        assert_eq!(name_for(&Mode::Call, at), "PH261207223227");
        assert_eq!(date_of("20261207223227"), "2026-12-07");
        assert_eq!(date_of("PH261207223227"), "2026-12-07");
    }
}
