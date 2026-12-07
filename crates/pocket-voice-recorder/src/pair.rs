//! Pairing a reset Pocket with a session key of its own, without the vendor app.
//!
//! After a hardware reset the device takes the first session key it is sent and refuses
//! every other one from then on. It drops the connection about a second after taking
//! one, so [`pair`] checks the pairing over a new connection, setting the clock on the
//! way.
//!
//! Save the key before calling [`pair`]: once the device takes it, it refuses any other,
//! so the key must survive the process dying right after it is sent.

use std::time::Duration;

use jiff::Timestamp;

use crate::error::{Error, Result};
use crate::link::Transport;
use crate::session::{Connection, LoginOutcome, Timing};
use crate::types::{Firmware, SessionKey};

/// How [`pair`] checks the pairing.
#[derive(Debug, Clone)]
pub struct PairOptions {
    /// The pause before each check connection.
    pub reconnect_delay: Duration,
    /// Check connections to try.
    pub checks: u32,
    /// Timings for each connection.
    pub timing: Timing,
}

impl Default for PairOptions {
    fn default() -> Self {
        Self {
            reconnect_delay: Duration::from_secs(2),
            checks: 3,
            timing: Timing::default(),
        }
    }
}

/// What [`pair`] reports while it works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PairEvent {
    /// The key is on its way: from here on the device may have taken it.
    KeySent,
    /// A check connection is starting.
    Checking {
        /// Its number, from 1.
        attempt: u32,
    },
}

/// How a pairing went. Every outcome but [`Refused`](Self::Refused) may have left the
/// device with the new key; see [`key_may_be_set`](Self::key_may_be_set).
#[derive(Debug)]
#[non_exhaustive]
pub enum PairOutcome {
    /// The device took the key and accepted it again over a new connection, which set
    /// its clock.
    Paired {
        /// Battery percentage.
        battery: u8,
        /// Firmware version.
        firmware: Firmware,
    },
    /// The device took the key, but no second connection came through to check it.
    PairedUnchecked,
    /// The device already has a key and refused this one; nothing changed.
    Refused,
    /// The device took the key, then refused it over a new connection: it was probably
    /// not freshly reset.
    RefusedOnReconnect,
    /// The device did not answer the key. It may have taken it anyway.
    NoAnswer,
    /// The connection failed after the key was sent.
    Interrupted(Error),
}

impl PairOutcome {
    /// Whether the device may now expect the new key, so it must be kept.
    pub fn key_may_be_set(&self) -> bool {
        !matches!(self, Self::Refused)
    }
}

/// Sends `key` to the reset device at `address` and checks that it took it.
///
/// Fails only before the key is sent (when [`PairEvent::KeySent`] has not been reported),
/// in which case the device is unchanged.
pub async fn pair<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    options: &PairOptions,
    mut on_event: impl FnMut(PairEvent) + Send,
) -> Result<PairOutcome> {
    let connection = Connection::open_with(transport, address, options.timing.clone()).await?;
    on_event(PairEvent::KeySent);
    match connection.login(key).await {
        Ok(LoginOutcome::Accepted(pocket)) => pocket.close().await,
        Ok(LoginOutcome::Rejected) => return Ok(PairOutcome::Refused),
        Ok(LoginOutcome::NoAnswer(connection)) => {
            connection.close().await;
            return Ok(PairOutcome::NoAnswer);
        }
        Err(error) => return Ok(PairOutcome::Interrupted(error)),
    }
    for attempt in 1..=options.checks {
        tokio::time::sleep(options.reconnect_delay).await;
        on_event(PairEvent::Checking { attempt });
        match check(transport, address, key, options).await {
            Ok(Some(outcome)) => return Ok(outcome),
            Ok(None) => {}
            Err(error) => tracing::debug!(%error, attempt, "pairing check failed"),
        }
    }
    Ok(PairOutcome::PairedUnchecked)
}

async fn check<T: Transport>(
    transport: &T,
    address: &str,
    key: &SessionKey,
    options: &PairOptions,
) -> Result<Option<PairOutcome>> {
    let connection = Connection::open_with(transport, address, options.timing.clone()).await?;
    let pocket = match connection.login(key).await? {
        LoginOutcome::Accepted(pocket) => pocket,
        LoginOutcome::Rejected => return Ok(Some(PairOutcome::RefusedOnReconnect)),
        LoginOutcome::NoAnswer(connection) => {
            connection.close().await;
            return Ok(None);
        }
    };
    let details = async {
        pocket.set_time(Timestamp::now()).await?;
        Ok::<_, Error>((pocket.battery().await?, pocket.firmware().await?))
    }
    .await;
    pocket.close().await;
    let (battery, firmware) = details?;
    Ok(Some(PairOutcome::Paired { battery, firmware }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimulatedPocket;

    fn new_key() -> SessionKey {
        "NEWKEY0123456789".parse().unwrap()
    }

    fn options() -> PairOptions {
        PairOptions::default()
    }

    async fn pair_sim(sim: &SimulatedPocket, events: &mut Vec<PairEvent>) -> Result<PairOutcome> {
        pair(sim, SimulatedPocket::ADDRESS, &new_key(), &options(), |e| {
            events.push(e);
        })
        .await
    }

    #[tokio::test(start_paused = true)]
    async fn pairs_a_reset_device_and_sets_its_clock() {
        let sim = SimulatedPocket::new().reset().with_battery(77);
        let mut events = Vec::new();
        let outcome = pair_sim(&sim, &mut events).await.unwrap();
        assert!(
            matches!(&outcome, PairOutcome::Paired { battery: 77, firmware } if firmware.as_str() == "1.8.9"),
            "{outcome:?}"
        );
        assert_eq!(sim.key().as_deref(), Some("NEWKEY0123456789"));
        assert!(sim.clock().is_some());
        assert_eq!(
            events,
            [PairEvent::KeySent, PairEvent::Checking { attempt: 1 }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_with_a_key_refuses_and_is_left_alone() {
        let sim = SimulatedPocket::new();
        let outcome = pair_sim(&sim, &mut Vec::new()).await.unwrap();
        assert!(matches!(outcome, PairOutcome::Refused));
        assert!(!outcome.key_may_be_set());
        assert_eq!(sim.key().as_deref(), Some(SimulatedPocket::KEY));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_may_have_set_the_key() {
        let sim = SimulatedPocket::new().reset();
        sim.faults(|f| f.silent_logins = 1);
        let outcome = pair_sim(&sim, &mut Vec::new()).await.unwrap();
        assert!(matches!(outcome, PairOutcome::NoAnswer));
        assert!(outcome.key_may_be_set());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_connection_fails_before_the_key_is_sent() {
        let sim = SimulatedPocket::new().reset();
        sim.faults(|f| f.failed_connects = 1);
        let mut events = Vec::new();
        assert!(pair_sim(&sim, &mut events).await.is_err());
        assert_eq!(events, []);
        assert_eq!(sim.key(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_check_still_reports_the_pairing() {
        let sim = SimulatedPocket::new().reset();
        let mut events = Vec::new();
        let outcome = pair(
            &sim,
            SimulatedPocket::ADDRESS,
            &new_key(),
            &options(),
            |e| {
                if e == PairEvent::KeySent {
                    sim.faults(|f| f.failed_connects = 3);
                }
                events.push(e);
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, PairOutcome::PairedUnchecked),
            "{outcome:?}"
        );
        assert_eq!(events.len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_reconnect_is_a_failed_pairing() {
        let sim = SimulatedPocket::new().reset();
        let other = sim.clone();
        let outcome = pair(
            &sim,
            SimulatedPocket::ADDRESS,
            &new_key(),
            &options(),
            move |e| {
                if let PairEvent::Checking { .. } = e {
                    other.set_key("SOMEONEELSE00000");
                }
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, PairOutcome::RefusedOnReconnect),
            "{outcome:?}"
        );
        assert!(outcome.key_may_be_set());
    }
}
