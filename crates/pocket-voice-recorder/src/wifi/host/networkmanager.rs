//! Linux with NetworkManager (`nmcli`).

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::Instant;

use super::{Common, HostWifi, HostWifiError, PROFILE, System};

/// Linux with NetworkManager (`nmcli`).
#[derive(Debug)]
pub struct NetworkManager<S> {
    common: Common<S>,
    original: Option<String>,
}

impl<S: System> NetworkManager<S> {
    /// Switches `iface` (default: the first WiFi device) to the access point at `host`.
    pub fn new(system: S, host: Ipv4Addr, iface: Option<String>) -> Self {
        Self {
            common: Common {
                system,
                host,
                iface,
            },
            original: None,
        }
    }

    async fn nmcli(&self, args: &[&str]) -> super::CommandOutput {
        self.common.run("nmcli", args).await
    }

    /// The state of the temporary profile, `activating`, `activated`, …, or "" when it
    /// is not active.
    async fn state(&self) -> String {
        let output = self
            .common
            .run_for(
                Duration::from_secs(5),
                "nmcli",
                &["-t", "-f", "GENERAL.STATE", "connection", "show", PROFILE],
            )
            .await;
        if !output.success() {
            return String::new();
        }
        output
            .stdout
            .trim()
            .rsplit_once(':')
            .map_or(output.stdout.trim(), |(_, state)| state)
            .to_owned()
    }

    async fn is_up(&self) -> bool {
        matches!(self.state().await.as_str(), "activating" | "activated")
    }
}

impl<S: System> HostWifi for NetworkManager<S> {
    fn name(&self) -> &'static str {
        "networkmanager"
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        let output = self
            .nmcli(&["-t", "-f", "DEVICE,TYPE,STATE", "device"])
            .await;
        if !output.success() {
            return Err(HostWifiError::new(format!(
                "nmcli is not usable: {}",
                output.text()
            )));
        }
        if self.common.iface.is_none() {
            let wifi = output
                .stdout
                .lines()
                .map(split_terse)
                .find(|fields| fields.len() >= 3 && fields[1] == "wifi")
                .ok_or_else(|| HostWifiError::new("no WiFi device found by NetworkManager"))?;
            self.common.iface = Some(wifi[0].clone());
        }
        tracing::info!(iface = self.common.iface(), "using");
        let active = self
            .nmcli(&[
                "-t",
                "-f",
                "NAME,UUID,TYPE,DEVICE",
                "connection",
                "show",
                "--active",
            ])
            .await;
        for fields in active.stdout.lines().map(split_terse) {
            if fields.len() >= 4 && fields[3] == self.common.iface() {
                tracing::info!(network = %fields[0], uuid = %fields[1], "currently on");
                self.original = Some(fields[1].clone());
            }
        }
        Ok(())
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        self.nmcli(&["connection", "delete", PROFILE]).await;
        let iface = self.common.iface().to_owned();
        let output = self
            .nmcli(&[
                "connection",
                "add",
                "type",
                "wifi",
                "ifname",
                &iface,
                "con-name",
                PROFILE,
                "ssid",
                ssid,
                "autoconnect",
                "no",
                "802-11-wireless.hidden",
                "yes",
                "wifi-sec.key-mgmt",
                "wpa-psk",
                "wifi-sec.psk",
                password,
                "ipv4.method",
                "auto",
                "ipv4.never-default",
                "yes",
                "ipv6.method",
                "disabled",
            ])
            .await;
        if output.success() {
            Ok(())
        } else {
            Err(HostWifiError::new(format!(
                "could not create the WiFi profile: {}",
                output.text()
            )))
        }
    }

    async fn join(&mut self, ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        let iface = self.common.iface().to_owned();
        let mut attempt = 0;
        while Instant::now() < deadline {
            if self.is_up().await {
                if self
                    .common
                    .wait_for_address(Duration::from_secs(1))
                    .await
                    .is_some()
                {
                    tracing::info!(ssid, attempt, "joined");
                    return Ok(true);
                }
                continue;
            }
            attempt += 1;
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .as_secs()
                .max(3);
            let output = self
                .common
                .run_for(
                    Duration::from_secs(wait + 5),
                    "nmcli",
                    &[
                        "--wait",
                        &wait.to_string(),
                        "connection",
                        "up",
                        PROFILE,
                        "ifname",
                        &iface,
                    ],
                )
                .await;
            let settle = if output.success() {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(500)
            };
            if self.common.wait_for_address(settle).await.is_some() {
                tracing::info!(ssid, attempt, "joined");
                return Ok(true);
            }
            tracing::info!(attempt, result = %output.summary(), "join attempt failed");
            if !self.is_up().await {
                self.common
                    .run_for(
                        Duration::from_secs(5),
                        "nmcli",
                        &["device", "wifi", "rescan", "ifname", &iface, "ssid", ssid],
                    )
                    .await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        Ok(false)
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        self.common
            .run_for(
                Duration::from_secs(15),
                "nmcli",
                &["connection", "down", PROFILE],
            )
            .await;
        Ok(())
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        let mut problems = Vec::new();
        if let Some(original) = self.original.clone() {
            let output = self
                .common
                .run_for(
                    Duration::from_secs(40),
                    "nmcli",
                    &["--wait", "30", "connection", "up", "uuid", &original],
                )
                .await;
            if !output.success() {
                problems.push(format!(
                    "could not rejoin the original network: {}",
                    output.text()
                ));
            }
        } else {
            self.nmcli(&["connection", "down", PROFILE]).await;
        }
        let output = self.nmcli(&["connection", "delete", PROFILE]).await;
        if !output.success() {
            problems.push(format!(
                "could not remove the profile {PROFILE}: {}",
                output.text()
            ));
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(HostWifiError::new(problems.join("; ")))
        }
    }
}

/// Splits a line of `nmcli -t` output, which escapes `:` inside fields as `\:`.
pub fn split_terse(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for c in line.chars() {
        match c {
            _ if escaped => {
                current.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            ':' => fields.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    fields.push(current);
    fields
}

#[cfg(test)]
mod tests {
    use super::super::CommandOutput;
    use super::super::fake::FakeSystem;
    use super::*;

    fn backend(system: &FakeSystem) -> NetworkManager<FakeSystem> {
        NetworkManager::new(system.clone(), Ipv4Addr::new(192, 168, 200, 1), None)
    }

    #[test]
    fn terse_output_keeps_escaped_colons() {
        assert_eq!(
            split_terse(r"Cafe\: Guest:abc:wifi"),
            ["Cafe: Guest", "abc", "wifi"]
        );
        assert_eq!(split_terse(""), [""]);
        assert_eq!(split_terse(r"a\\b:c"), [r"a\b", "c"]);
    }

    #[tokio::test]
    async fn setup_finds_the_wifi_device_and_the_network_it_is_on() {
        let system = FakeSystem::default();
        system.reply(
            "nmcli -t -f DEVICE,TYPE,STATE device",
            [CommandOutput::ok(
                "eth0:ethernet:connected\nwlp2s0:wifi:connected\n",
            )],
        );
        system.reply(
            "nmcli -t -f NAME,UUID,TYPE,DEVICE connection show --active",
            [CommandOutput::ok(
                "Wired:1111:802-3-ethernet:eth0\nHome\\: 5G:2222:802-11-wireless:wlp2s0\n",
            )],
        );
        let mut nm = backend(&system);
        nm.setup().await.unwrap();
        assert_eq!(nm.common.iface(), "wlp2s0");
        assert_eq!(nm.original.as_deref(), Some("2222"));
    }

    #[tokio::test]
    async fn setup_fails_without_a_wifi_device() {
        let system = FakeSystem::default();
        system.reply(
            "nmcli -t -f DEVICE",
            [CommandOutput::ok("eth0:ethernet:connected\n")],
        );
        assert!(backend(&system).setup().await.is_err());
        system.reply(
            "nmcli -t -f DEVICE",
            [CommandOutput::failed(8, "not running")],
        );
        let error = backend(&system).setup().await.unwrap_err();
        assert!(error.0.contains("not running"));
    }

    #[tokio::test]
    async fn prepare_makes_a_hidden_profile_that_never_becomes_the_default_route() {
        let system = FakeSystem::default();
        let mut nm = NetworkManager::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("wlan0".into()),
        );
        nm.prepare("PKT01-ABCD", "SECRET12").await.unwrap();
        let add = system
            .calls()
            .into_iter()
            .find(|c| c.starts_with("nmcli connection add"))
            .unwrap();
        for part in [
            "ifname wlan0",
            "ssid PKT01-ABCD",
            "802-11-wireless.hidden yes",
            "wifi-sec.psk SECRET12",
            "ipv4.never-default yes",
            "autoconnect no",
        ] {
            assert!(add.contains(part), "{add}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn join_never_reissues_a_connect_in_progress() {
        let system = FakeSystem::default();
        system.reply(
            "nmcli -t -f GENERAL.STATE connection show",
            [
                CommandOutput::failed(10, ""),
                CommandOutput::ok("GENERAL.STATE:activating\n"),
            ],
        );
        let mut nm = NetworkManager::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("wlan0".into()),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let joining = tokio::spawn({
            let system = system.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(12)).await;
                system.set_address(Some(Ipv4Addr::new(192, 168, 200, 2)));
            }
        });
        assert!(nm.join("PKT01-ABCD", deadline).await.unwrap());
        joining.await.unwrap();
        let ups = system
            .calls()
            .iter()
            .filter(|c| c.contains("connection up"))
            .count();
        assert_eq!(ups, 1, "{:?}", system.calls());
    }

    #[tokio::test(start_paused = true)]
    async fn join_gives_up_at_the_deadline() {
        let system = FakeSystem::default();
        system.reply("nmcli -t -f GENERAL.STATE", [CommandOutput::failed(10, "")]);
        system.reply(
            "nmcli --wait",
            [CommandOutput::failed(4, "Error: no network")],
        );
        let mut nm = NetworkManager::new(
            system.clone(),
            Ipv4Addr::new(192, 168, 200, 1),
            Some("wlan0".into()),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(!nm.join("PKT01-ABCD", deadline).await.unwrap());
        assert!(system.calls().iter().any(|c| c.contains("wifi rescan")));
    }

    #[tokio::test]
    async fn restore_rejoins_the_original_network_and_removes_the_profile() {
        let system = FakeSystem::default();
        let mut nm = backend(&system);
        nm.original = Some("2222".into());
        nm.restore().await.unwrap();
        let calls = system.calls();
        assert!(calls[0].ends_with("connection up uuid 2222"), "{calls:?}");
        assert_eq!(calls[1], format!("nmcli connection delete {PROFILE}"));
    }

    #[tokio::test]
    async fn restore_reports_what_failed() {
        let system = FakeSystem::default();
        system.reply(
            "nmcli --wait 30",
            [CommandOutput::failed(4, "no such network")],
        );
        let mut nm = backend(&system);
        nm.original = Some("2222".into());
        let error = nm.restore().await.unwrap_err();
        assert!(error.0.contains("no such network"));
        assert!(
            system
                .calls()
                .iter()
                .any(|c| c.contains("connection delete"))
        );
    }
}
