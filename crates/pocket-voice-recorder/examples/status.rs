//! Connects to a real Pocket and prints its status and recordings.
//!
//! ```console
//! $ POCKET_ADDRESS=... POCKET_SESSION_KEY=... cargo run --example status
//! ```

#![allow(clippy::print_stdout)]

use pocket_voice_recorder::ble::BleTransport;
use pocket_voice_recorder::{Pocket, SessionKey};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::var("POCKET_ADDRESS")?;
    let key: SessionKey = std::env::var("POCKET_SESSION_KEY")?.parse()?;

    let transport = BleTransport::new().await?;
    let pocket = Pocket::connect(&transport, &address, &key).await?;
    let status = pocket.status().await?;
    if let Some(firmware) = &status.firmware {
        println!("firmware: {firmware}");
    }
    if let Some(battery) = status.battery {
        println!("battery:  {battery}%");
    }
    if let Some(storage) = &status.storage {
        println!(
            "storage:  {} of {} MB used",
            storage.used_mb(),
            storage.total_mb
        );
    }
    for recording in pocket.recordings().await? {
        println!("{recording}");
    }
    pocket.close().await;
    Ok(())
}
