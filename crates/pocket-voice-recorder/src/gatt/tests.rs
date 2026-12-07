use std::time::Duration;

use super::*;
use crate::sim::{SimGatt, SimulatedPocket};

const DEVICE_NAME: Uuid = Uuid::from_u128(0x0000_2a00_0000_1000_8000_0080_5f9b_34fb);

async fn open(sim: &SimulatedPocket) -> (SimGatt, Notifications) {
    sim.open_gatt(SimulatedPocket::ADDRESS, Duration::from_secs(5))
        .await
        .unwrap()
}

#[test]
fn properties_print_short_and_long() {
    let p = Properties {
        read: true,
        write_without_response: true,
        notify: true,
        ..Properties::default()
    };
    assert_eq!(p.to_string(), "R Wn N");
    assert_eq!(p.names(), ["read", "write-without-response", "notify"]);
    assert!(p.writable() && p.notifies());
}

#[test]
fn hints_follow_upstream() {
    let notify_only = Properties {
        notify: true,
        ..Properties::default()
    };
    let both = Properties {
        write: true,
        notify: true,
        ..Properties::default()
    };
    let write_only = Properties {
        write: true,
        ..Properties::default()
    };
    assert_eq!(notify_only.hint(), Some("possible audio stream"));
    assert_eq!(both.hint(), Some("bidirectional (control?)"));
    assert_eq!(write_only.hint(), Some("write-only (command?)"));
    assert_eq!(Properties::default().hint(), None);
}

#[test]
fn names_and_short_forms() {
    assert_eq!(short_uuid(uuids::BATTERY_LEVEL), "2A19");
    assert_eq!(short_uuid(uuids::COMMAND), "001120A3");
    assert_eq!(
        service_name(uuids::BATTERY_SERVICE),
        Some("Battery Service")
    );
    assert_eq!(service_name(uuids::POCKET_SERVICE), Some("Pocket"));
    assert_eq!(characteristic_name(DEVICE_NAME), Some("Device Name"));
    assert_eq!(characteristic_name(uuids::AUDIO), Some("Pocket audio"));
    assert_eq!(characteristic_name(Uuid::from_u128(1)), None);
}

#[test]
fn bytes_are_shown_as_hex_and_text() {
    assert_eq!(describe_bytes(b"MCU&B", 32), "4d 43 55 26 42  [MCU&B]");
    assert_eq!(
        describe_bytes(&[0, 1, 0x41], 2),
        "00 01...  [..…]".replace('…', "...")
    );
    assert_eq!(as_text(b"PKT01\0\0").as_deref(), Some("PKT01"));
    assert_eq!(as_text(&[0x50]).as_deref(), Some("P"));
    assert_eq!(as_text(&[0xff, 0x00]), None);
    assert_eq!(as_text(&[0x01]), None);
}

#[test]
fn mp3_starts_at_the_first_sync_word() {
    assert_eq!(mp3_from(&[0, 0, 0xff, 0xf3, 1]), Some(&[0xff, 0xf3, 1][..]));
    assert_eq!(mp3_from(&[0; 300]), None);
}

#[tokio::test(start_paused = true)]
async fn explore_reads_what_can_be_read() {
    let sim = SimulatedPocket::new();
    let (link, _notifications) = open(&sim).await;
    let explored = explore(&link).await;
    let value = |uuid| {
        explored
            .iter()
            .flat_map(|s| &s.characteristics)
            .find(|c| c.characteristic.uuid == uuid)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(
        value(DEVICE_NAME),
        Some(Ok(b"PKT01_GREY_SIM00001".to_vec()))
    );
    assert_eq!(value(uuids::BATTERY_LEVEL), Some(Ok(vec![80])));
    assert_eq!(value(uuids::AUDIO), None);
    assert!(explored.iter().any(|s| s.uuid == uuids::POCKET_SERVICE));
}

#[tokio::test(start_paused = true)]
async fn sniff_collects_what_arrives() {
    let sim = SimulatedPocket::new();
    let (link, mut notifications) = open(&sim).await;
    let mut seen = 0;
    let (sniffed, ()) = tokio::join!(
        sniff(
            &link,
            &mut notifications,
            Duration::from_secs(2),
            &[uuids::UART_RX],
            std::future::pending(),
            |_| seen += 1
        ),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            link.write(uuids::COMMAND, b"APP&SK&SIMKEY0123456789", false)
                .await
                .unwrap();
        }
    );
    assert!(sniffed.subscribed.contains(&uuids::AUDIO));
    assert!(!sniffed.subscribed.contains(&uuids::UART_RX));
    assert!(!sniffed.disconnected);
    let (busiest, stream) = sniffed.busiest().unwrap();
    assert_eq!(busiest, uuids::COMMAND);
    assert!(stream.data.starts_with(b"MCU&SK&OK"), "{:?}", stream.data);
    assert_eq!(stream.packets, seen);
    assert_eq!(sniffed.elapsed, Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn sniff_reports_a_dropped_connection() {
    let sim = SimulatedPocket::new();
    let (link, mut notifications) = open(&sim).await;
    let sniffed = sniff(
        &link,
        &mut notifications,
        Duration::from_secs(5),
        &[],
        std::future::pending(),
        |_| {},
    )
    .await;
    assert_eq!(sniffed.refused.len(), 1);
    assert_eq!(sniffed.refused[0].0, uuids::UART_RX);
    assert!(sniffed.disconnected);
    assert!(sniffed.elapsed < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn sniff_stops_when_asked() {
    let sim = SimulatedPocket::new();
    let (link, mut notifications) = open(&sim).await;
    let sniffed = sniff(
        &link,
        &mut notifications,
        Duration::from_secs(30),
        &[uuids::UART_RX],
        tokio::time::sleep(Duration::from_secs(1)),
        |_| {},
    )
    .await;
    assert_eq!(sniffed.elapsed, Duration::from_secs(1));
    assert!(!sniffed.disconnected);
}

#[tokio::test(start_paused = true)]
async fn probe_collects_the_answers_to_a_write() {
    let sim = SimulatedPocket::new();
    let (link, mut notifications) = open(&sim).await;
    assert_eq!(subscribe_all(&link, &[uuids::UART_RX]).await.len(), 3);
    let command = writable(&link)
        .into_iter()
        .find(|c| c.uuid == uuids::COMMAND)
        .unwrap();
    let responses = probe(
        &link,
        &mut notifications,
        &command,
        b"APP&SK&SIMKEY0123456789",
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(responses.len(), 1);
    assert!(responses[0].notification.data.starts_with(b"MCU&SK&OK"));
    assert!(responses[0].after < Duration::from_secs(1));

    let silent = probe(
        &link,
        &mut notifications,
        &command,
        b"\x00",
        Duration::from_millis(500),
    )
    .await
    .unwrap();
    assert_eq!(silent, []);
}
