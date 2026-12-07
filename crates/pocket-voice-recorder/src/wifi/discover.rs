//! Sweeping the access point for listening sockets: a diagnostic for firmware other than
//! 1.7 and 1.8, on which the only listener is the transfer socket.
//!
//! Probing anything outside the device's subnet would report the user's own network, so
//! [`on_subnet`] says whether this machine is actually on it. Running out of file
//! descriptors looks exactly like a closed port, so a sweep that hits that is marked
//! unreliable rather than reported as a clean negative.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::task::JoinSet;

/// The address the OS would use to reach `host`. No packet is sent: an unconnected UDP
/// socket asks the routing table. `None` when there is no route.
pub fn local_address_for(host: Ipv4Addr) -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((host, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if !address.is_unspecified() => Some(address),
        _ => None,
    }
}

/// Whether `a` and `b` share their /24.
pub fn same_subnet24(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    a.octets()[..3] == b.octets()[..3]
}

/// Where this machine stands relative to the device's subnet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubnetCheck {
    /// No route to the host at all.
    NoRoute,
    /// This machine reaches the host from outside its /24: something else answers for it.
    Outside(Ipv4Addr),
    /// This machine has an address in the host's /24.
    On(Ipv4Addr),
}

/// Whether this machine holds an address in `host`'s /24. Being able to route to the host
/// is not enough: behind double NAT, `192.168.200.1` may well be someone's router.
pub fn on_subnet(host: Ipv4Addr) -> SubnetCheck {
    match local_address_for(host) {
        None => SubnetCheck::NoRoute,
        Some(address) if same_subnet24(address, host) => SubnetCheck::On(address),
        Some(address) => SubnetCheck::Outside(address),
    }
}

/// What a sweep found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortScan {
    /// The host swept.
    pub host: Ipv4Addr,
    /// Ports that accepted a connection, ascending.
    pub open: Vec<u16>,
    /// How many ports were to be swept.
    pub scanned: usize,
    /// False if the sweep ran out of file descriptors, so closed ports cannot be trusted.
    pub reliable: bool,
    /// What went wrong, if it was not reliable.
    pub error: Option<String>,
}

/// How a sweep runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    /// Ports to try.
    pub ports: RangeInclusive<u16>,
    /// How long one connection attempt may take.
    pub timeout: Duration,
    /// Connection attempts in flight at once. Kept well inside the usual descriptor limit
    /// (256 on macOS).
    pub workers: usize,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            ports: 1..=u16::MAX,
            timeout: Duration::from_millis(350),
            workers: 64,
        }
    }
}

/// Whether `error` means this process ran out of descriptors or buffers.
fn is_resource_exhaustion(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    const CODES: &[i32] = &[24, 23, 105];
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    const CODES: &[i32] = &[24, 23, 55];
    #[cfg(windows)]
    const CODES: &[i32] = &[10024, 10055];
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        windows
    )))]
    const CODES: &[i32] = &[24, 23];
    error
        .raw_os_error()
        .is_some_and(|code| CODES.contains(&code))
}

/// Sweeps `host` for listening TCP sockets, calling `on_open` for each as it is found.
pub async fn scan_ports(
    host: Ipv4Addr,
    options: &ScanOptions,
    on_open: impl FnMut(u16),
) -> PortScan {
    let first = *options.ports.start();
    let last = *options.ports.end();
    let scanned = if first <= last {
        usize::from(last - first) + 1
    } else {
        0
    };
    let next = Arc::new(AtomicUsize::new(0));
    let exhausted = Arc::new(AtomicBool::new(false));
    let (found_tx, mut found_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut workers = JoinSet::new();
    for _ in 0..options.workers.clamp(1, scanned.max(1)) {
        let next = Arc::clone(&next);
        let exhausted = Arc::clone(&exhausted);
        let found = found_tx.clone();
        let timeout = options.timeout;
        workers.spawn(async move {
            loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                if index >= scanned || exhausted.load(Ordering::SeqCst) {
                    return None;
                }
                let port = first + u16::try_from(index).unwrap_or(u16::MAX);
                let address = SocketAddr::from((host, port));
                match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(address)).await {
                    Ok(Ok(_)) => {
                        let _ = found.send(port);
                    }
                    Ok(Err(error)) if is_resource_exhaustion(&error) => {
                        exhausted.store(true, Ordering::SeqCst);
                        return Some(format!(
                            "out of file descriptors while probing port {port}: {error}"
                        ));
                    }
                    Ok(Err(_)) | Err(_) => {}
                }
            }
        });
    }
    drop(found_tx);
    let mut on_open = on_open;
    let mut open = Vec::new();
    let mut error = None;
    loop {
        tokio::select! {
            Some(port) = found_rx.recv() => {
                on_open(port);
                open.push(port);
            }
            joined = workers.join_next() => match joined {
                Some(Ok(Some(message))) => error = error.or(Some(message)),
                Some(_) => {}
                None => break,
            },
        }
    }
    while let Ok(port) = found_rx.try_recv() {
        on_open(port);
        open.push(port);
    }
    open.sort_unstable();
    PortScan {
        host,
        open,
        scanned,
        reliable: error.is_none(),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets_compare_by_their_first_three_octets() {
        let ap = Ipv4Addr::new(192, 168, 200, 1);
        assert!(same_subnet24(Ipv4Addr::new(192, 168, 200, 2), ap));
        assert!(!same_subnet24(Ipv4Addr::new(192, 168, 1, 2), ap));
    }

    #[test]
    fn loopback_is_on_its_own_subnet() {
        assert_eq!(
            on_subnet(Ipv4Addr::LOCALHOST),
            SubnetCheck::On(Ipv4Addr::LOCALHOST)
        );
    }

    #[test]
    fn exhaustion_is_told_from_a_closed_port() {
        assert!(!is_resource_exhaustion(
            &io::ErrorKind::ConnectionRefused.into()
        ));
        #[cfg(unix)]
        assert!(is_resource_exhaustion(&io::Error::from_raw_os_error(24)));
    }

    #[tokio::test]
    async fn finds_a_listening_port() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = tokio::spawn(async move {
            loop {
                let _ = listener.accept().await;
            }
        });
        let options = ScanOptions {
            ports: port.saturating_sub(5)..=port.saturating_add(5),
            timeout: Duration::from_millis(500),
            workers: 4,
        };
        let mut seen = Vec::new();
        let scan = scan_ports(Ipv4Addr::LOCALHOST, &options, |p| seen.push(p)).await;
        accept.abort();
        assert!(scan.reliable);
        assert_eq!(scan.scanned, 11);
        assert!(scan.open.contains(&port), "{scan:?}");
        assert_eq!(seen.len(), scan.open.len());
    }

    async fn listener() -> (u16, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = tokio::spawn(async move {
            loop {
                let _ = listener.accept().await;
            }
        });
        (port, accept)
    }

    async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        listener.local_addr().unwrap().port()
    }

    fn only(port: u16) -> ScanOptions {
        ScanOptions {
            ports: port..=port,
            timeout: Duration::from_millis(500),
            workers: 4,
        }
    }

    #[tokio::test]
    async fn a_closed_port_is_a_clean_negative() {
        let port = closed_port().await;
        let scan = scan_ports(Ipv4Addr::LOCALHOST, &only(port), |_| {}).await;
        assert_eq!(
            scan,
            PortScan {
                host: Ipv4Addr::LOCALHOST,
                open: Vec::new(),
                scanned: 1,
                reliable: true,
                error: None,
            }
        );
    }

    #[tokio::test]
    async fn open_ports_come_back_ascending() {
        let (a, accept_a) = listener().await;
        let (b, accept_b) = listener().await;
        let options = ScanOptions {
            ports: a.min(b)..=a.max(b),
            timeout: Duration::from_millis(500),
            workers: 16,
        };
        let scan = scan_ports(Ipv4Addr::LOCALHOST, &options, |_| {}).await;
        accept_a.abort();
        accept_b.abort();
        let mine: Vec<u16> = scan
            .open
            .iter()
            .copied()
            .filter(|p| *p == a || *p == b)
            .collect();
        assert_eq!(mine, [a.min(b), a.max(b)]);
        assert!(scan.open.is_sorted(), "{:?}", scan.open);
    }
}
