//! macOS (`networksetup`).
//!
//! macOS 14.4 and later hide the current network's name from programs without location
//! access: `networksetup -getairportnetwork` says `You are not associated with an
//! AirPort network` even when it is. So the original network is usually unknown, and
//! [`restore`](HostWifi::restore) turns WiFi off and on instead, which makes macOS rejoin
//! its preferred network by itself. The device's network is removed from the preferred
//! list first, so macOS does not pick it again.

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::Instant;

use super::{Common, HostWifi, HostWifiError, System};

/// macOS (`networksetup`).
#[derive(Debug)]
pub struct NetworkSetup<S> {
    common: Common<S>,
    original: Option<String>,
    credentials: Option<(String, String)>,
}

impl<S: System> NetworkSetup<S> {
    /// Switches `iface` (default: the Wi-Fi hardware port) to the access point at `host`.
    pub fn new(system: S, host: Ipv4Addr, iface: Option<String>) -> Self {
        Self {
            common: Common {
                system,
                host,
                iface,
            },
            original: None,
            credentials: None,
        }
    }

    async fn networksetup(&self, timeout: Duration, args: &[&str]) -> super::CommandOutput {
        self.common.run_for(timeout, "networksetup", args).await
    }

    /// Turns WiFi off and on, which leaves any network and lets macOS auto-join.
    async fn power_cycle(&self) -> Result<(), HostWifiError> {
        let iface = self.common.iface().to_owned();
        let off = self
            .networksetup(
                Duration::from_secs(15),
                &["-setairportpower", &iface, "off"],
            )
            .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let on = self
            .networksetup(Duration::from_secs(15), &["-setairportpower", &iface, "on"])
            .await;
        if off.success() && on.success() {
            Ok(())
        } else {
            Err(HostWifiError::new(format!(
                "could not turn WiFi off and on: {}",
                [off.text(), on.text()].join(" ").trim()
            )))
        }
    }
}

/// `networksetup` reports some failures with exit code 0.
fn reports_failure(output: &super::CommandOutput) -> bool {
    let text = output.text();
    !output.success()
        || ["Could not", "Error", "Failed", "failed"]
            .iter()
            .any(|marker| text.contains(marker))
}

impl<S: System> HostWifi for NetworkSetup<S> {
    fn name(&self) -> &'static str {
        "networksetup"
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        if self.common.iface.is_none() {
            let output = self
                .networksetup(Duration::from_secs(15), &["-listallhardwareports"])
                .await;
            if !output.success() {
                return Err(HostWifiError::new(format!(
                    "networksetup is not usable: {}",
                    output.text()
                )));
            }
            let iface = parse_hardware_ports(&output.stdout)
                .into_iter()
                .find(|(port, _)| port == "Wi-Fi" || port == "AirPort")
                .map(|(_, device)| device)
                .ok_or_else(|| HostWifiError::new("no Wi-Fi hardware port found"))?;
            self.common.iface = Some(iface);
        }
        let iface = self.common.iface().to_owned();
        let current = self
            .networksetup(Duration::from_secs(10), &["-getairportnetwork", &iface])
            .await;
        self.original = current
            .stdout
            .trim()
            .strip_prefix("Current Wi-Fi Network: ")
            .map(str::to_owned);
        tracing::info!(iface, original = ?self.original, "using");
        Ok(())
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        self.credentials = Some((ssid.to_owned(), password.to_owned()));
        Ok(())
    }

    async fn join(&mut self, ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        let password = self
            .credentials
            .as_ref()
            .map(|(_, password)| password.clone())
            .ok_or_else(|| HostWifiError::new("join before prepare"))?;
        let iface = self.common.iface().to_owned();
        let mut attempt = 0;
        while Instant::now() < deadline {
            if self.common.on_ap().is_some() {
                return Ok(true);
            }
            attempt += 1;
            // Blocks until it has associated or given up, so asking again afterwards
            // never interrupts a join in progress.
            let output = self
                .networksetup(
                    Duration::from_secs(45),
                    &["-setairportnetwork", &iface, ssid, &password],
                )
                .await;
            if reports_failure(&output) {
                tracing::info!(attempt, result = %output.summary(), "join attempt failed");
            }
            if self
                .common
                .wait_for_address(Duration::from_secs(5))
                .await
                .is_some()
            {
                tracing::info!(ssid, attempt, "joined");
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(false)
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        self.power_cycle().await
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        let iface = self.common.iface().to_owned();
        let mut problems = Vec::new();
        if let Some((ssid, _)) = self.credentials.take() {
            let output = self
                .networksetup(
                    Duration::from_secs(15),
                    &["-removepreferredwirelessnetwork", &iface, &ssid],
                )
                .await;
            if reports_failure(&output) {
                problems.push(format!(
                    "could not remove {ssid} from the preferred networks ({}); remove it in \
                     System Settings > Wi-Fi",
                    output.summary()
                ));
            }
        }
        let rejoined = match self.original.clone() {
            Some(original) => {
                let output = self
                    .networksetup(
                        Duration::from_secs(45),
                        &["-setairportnetwork", &iface, &original],
                    )
                    .await;
                !reports_failure(&output)
            }
            None => false,
        };
        if !rejoined && let Err(error) = self.power_cycle().await {
            problems.push(error.0);
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(HostWifiError::new(problems.join("; ")))
        }
    }
}

/// The (hardware port, device) pairs in `networksetup -listallhardwareports` output.
pub fn parse_hardware_ports(text: &str) -> Vec<(String, String)> {
    let mut ports = Vec::new();
    let mut port = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("Hardware Port: ") {
            port = Some(name.trim().to_owned());
        } else if let Some(device) = line.strip_prefix("Device: ")
            && let Some(name) = port.take()
        {
            ports.push((name, device.trim().to_owned()));
        }
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::super::CommandOutput;
    use super::super::fake::FakeSystem;
    use super::*;

    const PORTS: &str = "
Hardware Port: Thunderbolt Bridge
Device: bridge0
Ethernet Address: 36:74:08:b0:82:00

Hardware Port: Wi-Fi
Device: en0
Ethernet Address: 3c:22:fb:00:00:00
";

    fn backend(system: &FakeSystem) -> NetworkSetup<FakeSystem> {
        NetworkSetup::new(system.clone(), Ipv4Addr::new(192, 168, 200, 1), None)
    }

    #[test]
    fn parses_hardware_ports() {
        assert_eq!(
            parse_hardware_ports(PORTS),
            [
                ("Thunderbolt Bridge".to_owned(), "bridge0".to_owned()),
                ("Wi-Fi".to_owned(), "en0".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn setup_finds_wifi_even_when_the_network_name_is_hidden() {
        let system = FakeSystem::default();
        system.reply(
            "networksetup -listallhardwareports",
            [CommandOutput::ok(PORTS)],
        );
        system.reply(
            "networksetup -getairportnetwork",
            [CommandOutput::ok(
                "You are not associated with an AirPort network.\n",
            )],
        );
        let mut mac = backend(&system);
        mac.setup().await.unwrap();
        assert_eq!(mac.common.iface(), "en0");
        assert_eq!(mac.original, None);

        system.reply(
            "networksetup -getairportnetwork",
            [CommandOutput::ok("Current Wi-Fi Network: Home\n")],
        );
        let mut mac = backend(&system);
        mac.setup().await.unwrap();
        assert_eq!(mac.original.as_deref(), Some("Home"));
    }

    #[tokio::test(start_paused = true)]
    async fn joins_with_the_password_and_retries_a_failure() {
        let system = FakeSystem::default();
        system.reply(
            "networksetup -setairportnetwork en0 PKT",
            [
                CommandOutput::ok("Could not find network PKT.\n"),
                CommandOutput::ok(""),
            ],
        );
        let mut mac = NetworkSetup::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("en0".into()),
        );
        mac.prepare("PKT", "PASSWORD").await.unwrap();
        let address = tokio::spawn({
            let system = system.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(8)).await;
                system.set_address(Some(Ipv4Addr::new(192, 168, 200, 2)));
            }
        });
        assert!(
            mac.join("PKT", Instant::now() + Duration::from_secs(60))
                .await
                .unwrap()
        );
        address.await.unwrap();
        let joins = system
            .calls()
            .iter()
            .filter(|c| *c == "networksetup -setairportnetwork en0 PKT PASSWORD")
            .count();
        assert_eq!(joins, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn restore_forgets_the_device_network_and_power_cycles() {
        let system = FakeSystem::default();
        let mut mac = NetworkSetup::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("en0".into()),
        );
        mac.prepare("PKT", "PASSWORD").await.unwrap();
        mac.restore().await.unwrap();
        assert_eq!(
            system.calls(),
            [
                "networksetup -removepreferredwirelessnetwork en0 PKT",
                "networksetup -setairportpower en0 off",
                "networksetup -setairportpower en0 on",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn restore_rejoins_a_known_network_without_power_cycling() {
        let system = FakeSystem::default();
        let mut mac = NetworkSetup::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("en0".into()),
        );
        mac.original = Some("Home".into());
        mac.prepare("PKT", "PASSWORD").await.unwrap();
        mac.restore().await.unwrap();
        assert_eq!(
            system.calls().last().unwrap(),
            "networksetup -setairportnetwork en0 Home"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn restore_reports_a_network_it_could_not_forget() {
        let system = FakeSystem::default();
        system.reply(
            "networksetup -removepreferredwirelessnetwork",
            [CommandOutput::ok(
                "** Error: Unable to commit changes to network database.\n",
            )],
        );
        let mut mac = NetworkSetup::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("en0".into()),
        );
        mac.prepare("PKT", "PASSWORD").await.unwrap();
        let error = mac.restore().await.unwrap_err();
        assert!(error.0.contains("System Settings"), "{error}");
        assert!(system.calls().iter().any(|c| c.ends_with("en0 on")));
    }
}
