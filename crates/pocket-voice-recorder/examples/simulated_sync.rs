//! Downloads everything from a simulated Pocket into a folder, as `pocket download-all`
//! does. Needs no hardware:
//!
//! ```console
//! $ cargo run --example simulated_sync --features simulator
//! ```

#![allow(clippy::print_stdout)]

use pocket_voice_recorder::download::FetchOptions;
use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::store::Store;
use pocket_voice_recorder::sync::{Plan, Selection, SyncEvent, download_each, list_recordings};
use pocket_voice_recorder::{SessionKey, Timing};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let device = SimulatedPocket::new()
        .with_recording("2026-12-01", "20261201093000", 3)
        .with_recording("2026-12-03", "20261203080000", 2);
    let key: SessionKey = SimulatedPocket::KEY.parse()?;
    let address = SimulatedPocket::ADDRESS;

    let folder = tempfile::tempdir()?;
    let store = Store::new(folder.path());

    let listed = list_recordings(&device, address, &key, &Timing::default()).await?;
    let plan = Plan::new(&store, listed, &Selection::default());
    println!("{} to download", plan.todo.len());

    let report = download_each(
        &device,
        address,
        &key,
        &store,
        &plan.todo,
        &FetchOptions::default(),
        |event| {
            if let SyncEvent::Saved(saved) = event {
                println!("saved {}", saved.path.display());
            }
        },
    )
    .await?;
    println!(
        "{} saved, {} failed",
        report.saved.len(),
        report.failed.len()
    );
    Ok(())
}
