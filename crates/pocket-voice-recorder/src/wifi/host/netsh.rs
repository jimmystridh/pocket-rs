//! Windows (`netsh wlan`).

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::Instant;

use super::{Common, HostWifi, HostWifiError, PROFILE, System};

/// Windows (`netsh wlan`).
#[derive(Debug)]
pub struct Netsh<S> {
    common: Common<S>,
    original: Option<String>,
}

/// One interface in `netsh wlan show interfaces` output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetshInterface {
    /// Its name, e.g. `Wi-Fi`.
    pub name: String,
    /// The profile it is connected with.
    pub profile: Option<String>,
    /// The network it is on.
    pub ssid: Option<String>,
    /// `connected`, `disconnected`, … (translated).
    pub state: Option<String>,
}

impl<S: System> Netsh<S> {
    /// Switches `iface` (default: the first WiFi interface) to the access point at `host`.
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

    async fn netsh(&self, args: &[&str]) -> super::CommandOutput {
        self.common.run("netsh", args).await
    }

    async fn disconnected(&self) -> bool {
        let output = self
            .common
            .run_for(
                Duration::from_secs(5),
                "netsh",
                &["wlan", "show", "interfaces"],
            )
            .await;
        parse_netsh_interfaces(&output.stdout)
            .into_iter()
            .find(|i| i.name == self.common.iface())
            .and_then(|i| i.state)
            .is_some_and(|state| {
                matches!(state.to_lowercase().as_str(), "disconnected" | "getrennt")
            })
    }
}

impl<S: System> HostWifi for Netsh<S> {
    fn name(&self) -> &'static str {
        "netsh"
    }

    async fn setup(&mut self) -> Result<(), HostWifiError> {
        let output = self.netsh(&["wlan", "show", "interfaces"]).await;
        if !output.success() {
            return Err(HostWifiError::new(format!(
                "netsh wlan is not usable: {}",
                output.text()
            )));
        }
        let interfaces = parse_netsh_interfaces(&output.stdout);
        if interfaces.is_empty() {
            return Err(HostWifiError::new("no WiFi interface found by netsh"));
        }
        let chosen = interfaces
            .into_iter()
            .find(|i| {
                self.common
                    .iface
                    .as_ref()
                    .is_none_or(|name| *name == i.name)
            })
            .ok_or_else(|| {
                HostWifiError::new(format!("no WiFi interface named {}", self.common.iface()))
            })?;
        tracing::info!(iface = %chosen.name, profile = ?chosen.profile, "using");
        self.common.iface = Some(chosen.name);
        self.original = chosen.profile;
        Ok(())
    }

    async fn prepare(&mut self, ssid: &str, password: &str) -> Result<(), HostWifiError> {
        let iface = format!("interface={}", self.common.iface());
        self.netsh(&[
            "wlan",
            "delete",
            "profile",
            &format!("name={PROFILE}"),
            &iface,
        ])
        .await;
        let path = std::env::temp_dir().join(format!(
            "{PROFILE}-{}-{:08x}.xml",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::write(&path, windows_profile(ssid, password))
            .map_err(|e| HostWifiError::new(format!("could not write the WiFi profile: {e}")))?;
        let output = self
            .netsh(&[
                "wlan",
                "add",
                "profile",
                &format!("filename={}", path.display()),
                &iface,
                "user=current",
            ])
            .await;
        let _ = std::fs::remove_file(&path);
        if output.success() {
            Ok(())
        } else {
            Err(HostWifiError::new(format!(
                "could not add the WiFi profile: {}",
                output.text()
            )))
        }
    }

    async fn join(&mut self, ssid: &str, deadline: Instant) -> Result<bool, HostWifiError> {
        // Only ask again once the interface is disconnected: a second connect while
        // Windows is still associating restarts it, and the device drops its socket.
        let iface = format!("interface={}", self.common.iface());
        let mut attempt = 0;
        while Instant::now() < deadline {
            attempt += 1;
            let output = self
                .netsh(&[
                    "wlan",
                    "connect",
                    &format!("name={PROFILE}"),
                    &format!("ssid={ssid}"),
                    &iface,
                ])
                .await;
            if !output.success() {
                tracing::info!(attempt, result = %output.summary(), "join attempt failed");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            // netsh returns as soon as the request is queued; wait for DHCP meanwhile.
            while Instant::now() < deadline {
                if self
                    .common
                    .wait_for_address(Duration::from_secs(1))
                    .await
                    .is_some()
                {
                    tracing::info!(ssid, attempt, "joined");
                    return Ok(true);
                }
                if self.disconnected().await {
                    tracing::info!(attempt, "the interface is disconnected again");
                    break;
                }
            }
        }
        Ok(false)
    }

    async fn leave(&mut self) -> Result<(), HostWifiError> {
        let iface = format!("interface={}", self.common.iface());
        self.netsh(&["wlan", "disconnect", &iface]).await;
        Ok(())
    }

    async fn restore(&mut self) -> Result<(), HostWifiError> {
        let iface = format!("interface={}", self.common.iface());
        let mut problems = Vec::new();
        if let Some(original) = self.original.clone() {
            let output = self
                .netsh(&["wlan", "connect", &format!("name={original}"), &iface])
                .await;
            if !output.success() {
                problems.push(format!("could not rejoin {original}: {}", output.text()));
            }
        } else {
            self.netsh(&["wlan", "disconnect", &iface]).await;
        }
        let output = self
            .netsh(&[
                "wlan",
                "delete",
                "profile",
                &format!("name={PROFILE}"),
                &iface,
            ])
            .await;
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

/// The interfaces in `netsh wlan show interfaces` output. The labels are translated;
/// English and German are understood.
pub fn parse_netsh_interfaces(text: &str) -> Vec<NetshInterface> {
    let mut interfaces: Vec<NetshInterface> = Vec::new();
    for line in text.lines() {
        let Some((label, value)) = line
            .split_once(": ")
            .or_else(|| line.strip_suffix(':').map(|label| (label, "")))
        else {
            continue;
        };
        let value = value.trim();
        let label = label.trim().to_lowercase();
        if label == "name" {
            interfaces.push(NetshInterface {
                name: value.to_owned(),
                ..NetshInterface::default()
            });
            continue;
        }
        let Some(interface) = interfaces.last_mut() else {
            continue;
        };
        let slot = match label.as_str() {
            "profile" | "profil" => &mut interface.profile,
            "ssid" => &mut interface.ssid,
            "state" | "status" => &mut interface.state,
            _ => continue,
        };
        slot.get_or_insert_with(|| value.to_owned());
    }
    interfaces
}

/// A WLAN profile for the device's hidden WPA2 network.
pub fn windows_profile(ssid: &str, password: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{PROFILE}</name>
  <SSIDConfig>
    <SSID><name>{ssid}</name></SSID>
    <nonBroadcast>true</nonBroadcast>
  </SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>manual</connectionMode>
  <MSM>
    <security>
      <authEncryption>
        <authentication>WPA2PSK</authentication>
        <encryption>AES</encryption>
        <useOneX>false</useOneX>
      </authEncryption>
      <sharedKey>
        <keyType>passPhrase</keyType>
        <protected>false</protected>
        <keyMaterial>{password}</keyMaterial>
      </sharedKey>
    </security>
  </MSM>
</WLANProfile>
"#,
        ssid = escape_xml(ssid),
        password = escape_xml(password),
    )
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::CommandOutput;
    use super::super::fake::FakeSystem;
    use super::*;

    const ENGLISH: &str = "
There is 1 interface on the system:

    Name                   : Wi-Fi
    Description            : Intel(R) Wi-Fi 6 AX201 160MHz
    GUID                   : 0c1d...
    Physical address       : aa:bb:cc:dd:ee:ff
    State                  : connected
    SSID                   : Home
    BSSID                  : 11:22:33:44:55:66
    Profile                : Home
";

    const GERMAN: &str = "
Es ist 1 Schnittstelle auf dem System vorhanden:

    Name                   : WLAN
    Status                 : getrennt
    Profil                 : Büro
";

    #[test]
    fn parses_english_and_german_output() {
        assert_eq!(
            parse_netsh_interfaces(ENGLISH),
            [NetshInterface {
                name: "Wi-Fi".into(),
                profile: Some("Home".into()),
                ssid: Some("Home".into()),
                state: Some("connected".into()),
            }]
        );
        let german = parse_netsh_interfaces(GERMAN);
        assert_eq!(german[0].name, "WLAN");
        assert_eq!(german[0].state.as_deref(), Some("getrennt"));
        assert_eq!(german[0].profile.as_deref(), Some("Büro"));
    }

    #[test]
    fn several_interfaces_each_keep_their_fields() {
        let text = "Name : A\nState : connected\nName : B\nState : disconnected\n";
        let interfaces = parse_netsh_interfaces(text);
        assert_eq!(interfaces.len(), 2);
        assert_eq!(interfaces[1].state.as_deref(), Some("disconnected"));
    }

    #[test]
    fn the_profile_is_hidden_wpa2_and_escaped() {
        let xml = windows_profile("A&B", "p<w>\"'");
        assert!(xml.contains("<nonBroadcast>true</nonBroadcast>"));
        assert!(xml.contains("<name>A&amp;B</name>"));
        assert!(xml.contains("<keyMaterial>p&lt;w&gt;&quot;&apos;</keyMaterial>"));
        assert!(xml.contains("<authentication>WPA2PSK</authentication>"));
    }

    #[tokio::test]
    async fn setup_remembers_the_profile_in_use() {
        let system = FakeSystem::default();
        system.reply("netsh wlan show interfaces", [CommandOutput::ok(ENGLISH)]);
        let mut netsh = Netsh::new(system.clone(), Ipv4Addr::new(192, 168, 200, 1), None);
        netsh.setup().await.unwrap();
        assert_eq!(netsh.common.iface(), "Wi-Fi");
        assert_eq!(netsh.original.as_deref(), Some("Home"));

        let mut named = Netsh::new(
            system,
            Ipv4Addr::new(192, 168, 200, 1),
            Some("Other".into()),
        );
        assert!(named.setup().await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn join_waits_for_dhcp_and_restore_goes_back() {
        let system = FakeSystem::default();
        system.reply("netsh wlan show interfaces", [CommandOutput::ok(ENGLISH)]);
        system.joins_on("netsh wlan connect name=pocket-voice-recorder");
        let mut netsh = Netsh::new(system.clone(), Ipv4Addr::new(192, 168, 200, 1), None);
        netsh.setup().await.unwrap();
        netsh.prepare("PKT", "PW").await.unwrap();
        assert!(
            netsh
                .join("PKT", Instant::now() + Duration::from_secs(30))
                .await
                .unwrap()
        );
        netsh.restore().await.unwrap();
        let calls = system.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("netsh wlan add profile filename="))
        );
        assert!(
            calls
                .iter()
                .any(|c| c == "netsh wlan connect name=Home interface=Wi-Fi")
        );
        assert_eq!(
            calls.last().unwrap(),
            "netsh wlan delete profile name=pocket-voice-recorder interface=Wi-Fi"
        );
    }
}
