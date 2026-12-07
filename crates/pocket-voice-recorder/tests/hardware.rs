//! Against a real Pocket. Ignored by default; they only read from the device. None sends
//! a key other than the configured one: a device fresh from a reset would take it.
//!
//! ```console
//! $ set -a; . ./hw.env; set +a      # POCKET_ADDRESS and POCKET_SESSION_KEY
//! $ POCKET_HW=1 cargo test -p pocket-voice-recorder --test hardware -- --ignored --test-threads 1
//! ```

#![cfg(feature = "ble")]
#![allow(clippy::print_stdout, clippy::unwrap_used)]

use std::time::Duration;

use pocket_voice_recorder::ble::BleTransport;
use pocket_voice_recorder::download::{FetchOptions, fetch};
use pocket_voice_recorder::{Pocket, SessionKey, Transport};

struct Device {
    address: String,
    key: SessionKey,
}

/// The device under test, or `None` (the test passes vacuously) without `POCKET_HW=1`.
fn device() -> Option<Device> {
    if std::env::var("POCKET_HW").as_deref() != Ok("1") {
        println!("skipped: set POCKET_HW=1, POCKET_ADDRESS and POCKET_SESSION_KEY");
        return None;
    }
    let address = std::env::var("POCKET_ADDRESS").expect("POCKET_ADDRESS");
    let key = std::env::var("POCKET_SESSION_KEY")
        .expect("POCKET_SESSION_KEY")
        .parse()
        .expect("a valid session key");
    Some(Device { address, key })
}

#[tokio::test]
#[ignore = "needs a Pocket: POCKET_HW=1"]
async fn the_device_advertises() {
    let Some(device) = device() else { return };
    let transport = BleTransport::new().await.unwrap();
    let found = transport
        .find(&device.address, Duration::from_secs(15))
        .await
        .unwrap();
    let found = found.expect("the configured device is advertising");
    // The address is a secret of this machine's setup: print the rest only.
    println!("found {:?}, signal {:?} dBm", found.name, found.rssi);
    assert!(found.is_likely_pocket(), "named {:?}", found.name);
}

#[tokio::test]
#[ignore = "needs a Pocket: POCKET_HW=1"]
async fn status_and_listing() {
    let Some(device) = device() else { return };
    let transport = BleTransport::new().await.unwrap();
    let pocket = Pocket::connect(&transport, &device.address, &device.key)
        .await
        .unwrap();
    let status = pocket.status().await.unwrap();
    println!("{status:?}");
    assert!(status.battery.is_some_and(|b| b <= 100));
    assert!(status.firmware.is_some());
    assert!(status.storage.is_some_and(|s| s.total_mb > 0));
    let recordings = pocket.recordings().await.unwrap();
    println!("{} recording(s)", recordings.len());
    for recording in &recordings {
        println!("  {recording}");
    }
    pocket.close().await;
}

#[tokio::test]
#[ignore = "needs a Pocket: POCKET_HW=1"]
async fn the_shortest_recording_downloads_verified() {
    let Some(device) = device() else { return };
    let transport = BleTransport::new().await.unwrap();
    let pocket = Pocket::connect(&transport, &device.address, &device.key)
        .await
        .unwrap();
    let recordings = pocket.recordings().await.unwrap();
    pocket.close().await;
    let Some(shortest) = recordings
        .iter()
        .filter(|r| r.duration_s > 0)
        .min_by_key(|r| r.duration_s)
    else {
        println!("no recordings on the device; nothing to download");
        return;
    };
    // Give the device a moment to advertise again after the listing connection.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let fetched = fetch(
        &transport,
        &device.address,
        &device.key,
        shortest,
        &FetchOptions::default(),
        |_| {},
    )
    .await
    .unwrap();
    println!(
        "{shortest}: {} bytes in {} attempt(s), verified: {}",
        fetched.data.len(),
        fetched.attempts,
        fetched.verified
    );
    assert!(fetched.verified);
    assert_eq!(&fetched.data[..2], [0xff, 0xf3], "starts with an MP3 frame");
}
