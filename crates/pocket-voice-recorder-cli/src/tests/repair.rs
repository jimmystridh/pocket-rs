//! repair.

use pocket_voice_recorder::sim::SimulatedPocket;

use super::{DATE, Env, NAME};

/// What a download from firmware 1.8.9 saved before upstream #42: the last 192 bytes of
/// every full 4096-byte block twice.
fn with_duplicates(clean: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for block in clean.chunks(4096) {
        out.extend_from_slice(block);
        if block.len() == 4096 {
            out.extend_from_slice(&block[block.len() - 192..]);
        }
    }
    out
}

#[tokio::test]
async fn repairs_files_and_folders() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 2));
    let clean = env.pocket().recording(DATE, NAME).unwrap();
    let folder = env.dir.path().join("old");
    std::fs::create_dir_all(folder.join("a")).unwrap();
    let broken = folder.join("a/broken.mp3");
    std::fs::write(&broken, with_duplicates(&clean)).unwrap();
    std::fs::write(folder.join("fine.mp3"), &clean).unwrap();

    let run = env
        .run(&["repair", "--dry-run", folder.to_str().unwrap()])
        .await
        .ok();
    assert!(
        run.out.contains("would remove 1 duplicates (192 bytes)"),
        "{}",
        run.out
    );
    assert!(
        run.out
            .contains("Would fix 1 file(s); 1 had nothing to fix.")
    );
    assert_ne!(std::fs::read(&broken).unwrap(), clean);

    let run = env.run(&["repair", folder.to_str().unwrap()]).await.ok();
    assert!(run.out.contains("Fixed 1 file(s)"), "{}", run.out);
    assert_eq!(std::fs::read(&broken).unwrap(), clean);
    assert!(folder.join("a/broken.mp3.orig").exists());
}

#[tokio::test]
async fn repair_of_a_missing_path_fails() {
    let env = Env::new();
    let run = env.run(&["repair", "/no/such/file.mp3"]).await.failed(1);
    assert!(run.err.contains("does not exist"));
}
