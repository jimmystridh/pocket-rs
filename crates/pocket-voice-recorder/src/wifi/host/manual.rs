//! Any OS: the user joins by hand.

use std::net::Ipv4Addr;

use tokio::time::Instant;

use super::{Common, HostWifi, HostWifiError, System};

/// What the user should do now.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ManualStep {
    /// Join this network as soon as it appears.
    Join {
        /// Its SSID.
        ssid: String,
        /// Its password.
        password: String,
    },
    /// The access point is restarting; rejoin it when it is back.
    Rejoin,
    /// Switch back to the usual network.
    SwitchBack,
}

/// Any OS: the user joins by hand, told how through a prompt callback, while this waits
/// for an address on the device's subnet.
pub struct Manual<S> {
    common: Common<S>,
    prompt: Box<dyn FnMut(ManualStep) + Send>,
}

impl<S> std::fmt::Debug for Manual<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manual").finish_non_exhaustive()
    }
}

impl<S: System> Manual<S> {
    /// Waits for an address on the subnet of `host`, telling the user what to do through
    /// `prompt`.
    pub fn new(system: S, host: Ipv4Addr, prompt: impl FnMut(ManualStep) + Send + 'static) -> Self {
        Self {
            common: Common {
                system,
                host,
                iface: None,
            },
            prompt: Box::new(prompt),
        }
    }
}

impl<S: System> HostWifi for Manual<S> {
    fn name(&self) -> &'static str {
        "manual"
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        Ok(())
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        (self.prompt)(ManualStep::Join {
            ssid: ssid.to_owned(),
            password: password.to_owned(),
        });
        Ok(())
    }

    async fn join(&mut self, _ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        let wait = deadline.saturating_duration_since(Instant::now());
        Ok(self.common.wait_for_address(wait).await.is_some())
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        (self.prompt)(ManualStep::Rejoin);
        Ok(())
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        (self.prompt)(ManualStep::SwitchBack);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::super::fake::FakeSystem;
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn tells_the_user_each_step_and_waits_for_an_address() {
        let system = FakeSystem::default();
        let steps = Arc::new(Mutex::new(Vec::new()));
        let mut manual = Manual::new(system.clone(), Ipv4Addr::new(192, 168, 200, 1), {
            let steps = Arc::clone(&steps);
            move |step| steps.lock().unwrap().push(step)
        });
        manual.prepare("PKT", "PW").await.unwrap();
        assert!(
            !manual
                .join("PKT", Instant::now() + Duration::from_secs(5))
                .await
                .unwrap()
        );
        system.set_address(Some(Ipv4Addr::new(192, 168, 200, 2)));
        assert!(
            manual
                .join("PKT", Instant::now() + Duration::from_secs(5))
                .await
                .unwrap()
        );
        manual.leave().await.unwrap();
        manual.restore().await.unwrap();
        assert_eq!(
            *steps.lock().unwrap(),
            [
                ManualStep::Join {
                    ssid: "PKT".into(),
                    password: "PW".into()
                },
                ManualStep::Rejoin,
                ManualStep::SwitchBack
            ]
        );
    }
}
