//! Reading one file from the transfer socket.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

use super::WifiError;
use crate::TransferProgress;
use crate::protocol::{END_MARKER, MP3_SYNC_WORD};

/// How long [`receive`] waits for data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveOptions {
    /// For the first byte, after the switch to WiFi.
    pub first_byte_timeout: Duration,
    /// Between bytes after that.
    pub idle_timeout: Duration,
    /// For the end marker once the file is complete.
    pub marker_timeout: Duration,
}

impl Default for ReceiveOptions {
    fn default() -> Self {
        Self {
            first_byte_timeout: Duration::from_secs(15),
            idle_timeout: Duration::from_secs(15),
            marker_timeout: Duration::from_secs(3),
        }
    }
}

/// A file read from the transfer socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// Exactly the announced number of bytes.
    pub data: Vec<u8>,
    /// Whether the 10-byte end marker followed. A missing marker does not fail an
    /// otherwise complete file.
    pub marker_ok: bool,
}

/// The size is the device's word, so memory for more than this is taken only as it fills.
const MAX_PREALLOCATED: usize = 16 << 20;

/// Reads exactly `size` bytes from `stream`, then the end marker.
///
/// Fails with [`WifiError::Dropped`] if the connection closes or resets before any of the
/// file arrived, with [`WifiError::Incomplete`] if it ends or stalls part way (the caller
/// may try again on a fresh access point after either), and with [`WifiError::Transfer`]
/// if nothing ever arrives.
pub async fn receive<S: AsyncRead + Unpin>(
    stream: &mut S,
    size: u64,
    options: &ReceiveOptions,
    mut progress: impl FnMut(TransferProgress),
) -> Result<Received, WifiError> {
    let expected = usize::try_from(size)
        .map_err(|_| WifiError::Transfer(format!("announced size {size} is too large")))?;
    let mut data = Vec::with_capacity(expected.min(MAX_PREALLOCATED));
    let mut tail = Vec::new();
    let mut buf = vec![0; 64 * 1024];
    let mut timeout = options.first_byte_timeout;
    while data.len() < expected {
        let received = data.len();
        let read = match tokio::time::timeout(timeout, stream.read(&mut buf)).await {
            Err(_) if received == 0 => {
                return Err(WifiError::Transfer(format!(
                    "no data after {}s (expected {size} bytes)",
                    timeout.as_secs_f32()
                )));
            }
            Err(_) => {
                return Err(ended_early(
                    &data,
                    expected,
                    format!(
                        "stalled at {received} bytes after {}s (expected {size} bytes)",
                        timeout.as_secs_f32()
                    ),
                ));
            }
            Ok(Err(error)) => {
                return Err(ended_early(
                    &data,
                    expected,
                    format!("connection lost at {received} of {size} bytes: {error}"),
                ));
            }
            Ok(Ok(0)) => {
                // Depending on the platform, a reset can also read as a close.
                return Err(ended_early(
                    &data,
                    expected,
                    format!("the device closed the connection at {received} of {size} bytes"),
                ));
            }
            Ok(Ok(n)) => n,
        };
        let body = read.min(expected - received);
        data.extend_from_slice(&buf[..body]);
        tail.extend_from_slice(&buf[body..read]);
        timeout = if data.ends_with(&END_MARKER) {
            options.marker_timeout
        } else {
            options.idle_timeout
        };
        progress(TransferProgress {
            received: data.len() as u64,
            total: Some(size),
        });
    }
    while tail.len() < END_MARKER.len() {
        let want = END_MARKER.len() - tail.len();
        match tokio::time::timeout(options.marker_timeout, stream.read(&mut buf[..want])).await {
            // The file is complete; a reset or silence here only costs the marker.
            Err(_) | Ok(Err(_) | Ok(0)) => break,
            Ok(Ok(n)) => tail.extend_from_slice(&buf[..n]),
        }
    }
    if data.first().is_some_and(|&b| b != MP3_SYNC_WORD[0]) {
        tracing::warn!(head = %hex::encode(&data[..data.len().min(4)]), "the file does not start with an MP3 frame");
    }
    Ok(Received {
        data,
        marker_ok: tail.get(..END_MARKER.len()) == Some(&END_MARKER[..]),
    })
}

fn ended_early(data: &[u8], expected: usize, message: String) -> WifiError {
    if data.is_empty() {
        WifiError::Dropped(message)
    } else if let Some(sent) = data.strip_suffix(&END_MARKER) {
        WifiError::Incomplete(format!(
            "the device finished after {} of {expected} bytes; {} went missing on the way",
            sent.len(),
            expected - sent.len()
        ))
    } else {
        WifiError::Incomplete(message)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;

    use super::*;

    async fn receive_from(sent: Vec<u8>, size: u64, close: bool) -> Result<Received, WifiError> {
        let (mut client, mut device) = tokio::io::duplex(1024);
        let writer = tokio::spawn(async move {
            device.write_all(&sent).await.unwrap();
            if close {
                device.shutdown().await.unwrap();
                drop(device);
            } else {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
        let result = receive(&mut client, size, &ReceiveOptions::default(), |_| {}).await;
        writer.abort();
        result
    }

    fn file(size: usize) -> Vec<u8> {
        let mut data = vec![0xff, 0xf3];
        data.resize(size, 7);
        data
    }

    #[tokio::test(start_paused = true)]
    async fn reads_the_file_and_the_marker() {
        let sent = [file(5000), END_MARKER.to_vec()].concat();
        let received = receive_from(sent, 5000, true).await.unwrap();
        assert_eq!(received.data, file(5000));
        assert!(received.marker_ok);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_marker_does_not_fail_the_file() {
        let received = receive_from(file(5000), 5000, true).await.unwrap();
        assert_eq!(received.data.len(), 5000);
        assert!(!received.marker_ok);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wrong_marker_is_reported() {
        let sent = [file(10), b"0123456789".to_vec()].concat();
        assert!(!receive_from(sent, 10, true).await.unwrap().marker_ok);
    }

    #[tokio::test(start_paused = true)]
    async fn a_marker_that_waits_is_still_read() {
        let (mut client, mut device) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            device.write_all(&file(100)).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            device.write_all(&END_MARKER).await.unwrap();
            tokio::time::sleep(Duration::from_secs(3600)).await;
        });
        let received = receive(&mut client, 100, &ReceiveOptions::default(), |_| {})
            .await
            .unwrap();
        assert!(received.marker_ok);
    }

    #[tokio::test(start_paused = true)]
    async fn a_close_before_any_data_is_a_dropped_connection() {
        let error = receive_from(Vec::new(), 5000, true).await.unwrap_err();
        assert!(matches!(error, WifiError::Dropped(_)), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_close_part_way_fails_the_transfer() {
        let error = receive_from(file(100), 5000, true).await.unwrap_err();
        assert!(
            matches!(&error, WifiError::Incomplete(m) if m.contains("closed the connection at 100 of 5000")),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn silence_times_out() {
        let error = receive_from(Vec::new(), 5000, false).await.unwrap_err();
        assert!(
            matches!(&error, WifiError::Transfer(m) if m.starts_with("no data after 15s")),
            "{error}"
        );
        let error = receive_from(file(100), 5000, false).await.unwrap_err();
        assert!(
            matches!(&error, WifiError::Incomplete(m) if m.starts_with("stalled at 100 bytes")),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_marker_before_the_file_is_complete_tells_how_much_went_missing() {
        let started = tokio::time::Instant::now();
        let sent = [file(4507), END_MARKER.to_vec()].concat();
        for close in [false, true] {
            let error = receive_from(sent.clone(), 5000, close).await.unwrap_err();
            assert!(
                matches!(&error, WifiError::Incomplete(m)
                    if m == "the device finished after 4507 of 5000 bytes; 493 went missing on the way"),
                "{error}"
            );
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn reports_progress_against_the_announced_size() {
        let (mut client, mut device) = tokio::io::duplex(64);
        tokio::spawn(async move {
            device.write_all(&file(300)).await.unwrap();
        });
        let mut seen = Vec::new();
        receive(&mut client, 300, &ReceiveOptions::default(), |p| {
            seen.push(p);
        })
        .await
        .unwrap();
        assert_eq!(seen.last().unwrap().received, 300);
        assert!(seen.iter().all(|p| p.total == Some(300)));
        assert!(seen.len() > 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_file_needs_no_data() {
        let received = receive_from(END_MARKER.to_vec(), 0, true).await.unwrap();
        assert_eq!(received.data, b"");
        assert!(received.marker_ok);
    }
}
