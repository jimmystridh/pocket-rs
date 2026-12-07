//! download, download-all (sync), watch, and --exec.

use std::time::Duration;

use pocket_voice_recorder::sim::SimulatedPocket;
use pocket_voice_recorder::store::Sidecar;

use super::{
    DATE, Env, LATER, LATER_DATE, NAME, NONE, OTHER, audio_of, files_below, two_recordings,
};

#[tokio::test(start_paused = true)]
async fn download_saves_into_the_store_with_a_record() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    let path = env.recording_path(DATE, NAME);
    assert!(
        run.text().contains(&path.display().to_string()),
        "{}",
        run.text()
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        audio_of(env.pocket(), DATE, NAME)
    );
    let sidecar = Sidecar::read(&path).unwrap();
    assert!(sidecar.verified);
    assert_eq!(sidecar.duration_s, 3);
}

#[tokio::test(start_paused = true)]
async fn download_to_a_chosen_file() {
    let env = Env::with(two_recordings());
    let target = env.dir.path().join("here.mp3");
    let run = env
        .run(&[
            "download",
            "--date",
            DATE,
            "--timestamp",
            NAME,
            "-o",
            target.to_str().unwrap(),
            "--json",
        ])
        .await
        .ok();
    assert_eq!(run.json()["saved"]["path"], target.to_str().unwrap());
    assert!(target.exists());
    assert!(Sidecar::read(&target).is_some());
    assert_eq!(files_below(&env.output()), NONE);
}

#[tokio::test(start_paused = true)]
async fn download_of_a_recording_that_is_not_there() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["download", "--date", DATE, "--timestamp", OTHER])
        .await
        .failed(1);
    assert!(run.err.contains("not on the device"), "{}", run.err);
    assert_eq!(files_below(&env.output()), NONE);
}

#[tokio::test(start_paused = true)]
async fn download_rejects_unsafe_names() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["download", "--date", "../x", "--timestamp", NAME])
        .await
        .failed(1);
    assert!(run.err.contains("plain identifiers"), "{}", run.err);
    assert_eq!(env.pocket().commands(), NONE);
}

#[tokio::test(start_paused = true)]
async fn a_download_that_keeps_failing_saves_nothing() {
    let env = Env::with(two_recordings());
    env.pocket()
        .faults(|f| f.drop_link_after.extend([1000, 1000, 1000]));
    let run = env
        .run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .failed(1);
    assert!(run.err.contains("nothing saved"), "{}", run.err);
    assert_eq!(files_below(&env.output()), NONE);
}

#[tokio::test(start_paused = true)]
async fn download_all_fetches_everything_once() {
    let env = Env::with(two_recordings());
    let run = env.run(&["download-all"]).await.ok();
    assert!(
        run.out.contains("2 recording(s) to download"),
        "{}",
        run.out
    );
    assert!(run.out.contains("2 downloaded, 0 failed"));
    assert_eq!(
        files_below(&env.output()),
        [
            format!("{DATE}/{NAME}.mp3"),
            format!("{DATE}/{NAME}.mp3.json"),
            format!("{LATER_DATE}/{LATER}.mp3"),
            format!("{LATER_DATE}/{LATER}.mp3.json"),
        ]
    );

    // Upstream `test_download_all_says_once_when_everything_is_downloaded`.
    let run = env.run(&["sync"]).await.ok();
    assert!(
        run.out
            .contains("2 recording(s) to consider, all already downloaded"),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn download_all_into_a_flat_folder() {
    let env = Env::with(two_recordings());
    env.run(&["config", "set", "output.layout", "flat"])
        .await
        .ok();
    env.run(&["download-all"]).await.ok();
    assert_eq!(
        files_below(&env.output()),
        [
            format!("{NAME}.mp3"),
            format!("{NAME}.mp3.json"),
            format!("{LATER}.mp3"),
            format!("{LATER}.mp3.json"),
        ]
    );
    let run = env.run(&["sync"]).await.ok();
    assert!(run.out.contains("all already downloaded"), "{}", run.out);
    let run = env.run(&["doctor", "--no-scan"]).await;
    assert!(run.out.contains("2 recording(s)"), "{}", run.out);
}

#[tokio::test(start_paused = true)]
async fn a_copy_another_tool_took_is_not_downloaded_again_nor_deleted() {
    let env = Env::with(two_recordings());
    env.run(&["download-all"]).await.ok();
    std::fs::remove_file(env.recording_path(DATE, NAME)).unwrap();
    let run = env.run(&["download-all"]).await.ok();
    assert!(run.out.contains("all already downloaded"), "{}", run.out);
    let run = env.run(&["list", "--json"]).await.ok();
    let local: Vec<_> = run.json()["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["local"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(local, ["handed off", "verified"]);
    env.run(&["delete", "--downloaded", "--yes"]).await.ok();
    assert_eq!(env.pocket().recording_ids(), [format!("{DATE}/{NAME}")]);
}

#[tokio::test(start_paused = true)]
async fn the_layout_can_come_from_the_environment() {
    let mut env = Env::with(two_recordings());
    env.vars = env.vars.clone().with("POCKET_OUTPUT_LAYOUT", "flat");
    env.run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    assert!(env.output().join(format!("{NAME}.mp3")).is_file());
    env.vars = env.vars.clone().with("POCKET_OUTPUT_LAYOUT", "by-month");
    let run = env.run(&["list"]).await.failed(1);
    assert!(run.err.contains("output.layout"), "{}", run.err);
}

#[tokio::test(start_paused = true)]
async fn download_all_counts_only_what_it_downloaded() {
    let env = Env::with(two_recordings().with_recording(DATE, OTHER, 2));
    let existing = env.recording_path(DATE, NAME);
    std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
    std::fs::write(&existing, b"put here by another tool").unwrap();
    let run = env.run(&["download-all"]).await.ok();
    assert!(
        run.out
            .contains("2 recording(s) to download (1 already downloaded)"),
        "{}",
        run.out
    );
    assert!(run.out.contains("2 downloaded, 0 failed"), "{}", run.out);
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"put here by another tool"
    );
}

#[tokio::test(start_paused = true)]
async fn download_all_on_an_empty_device() {
    let env = Env::new();
    let run = env.run(&["download-all"]).await.ok();
    assert!(run.out.contains("No recordings on the device."));
}

#[tokio::test(start_paused = true)]
async fn download_all_when_since_matches_nothing() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["download-all", "--since", "2027-01-01"])
        .await
        .ok();
    assert!(
        run.out
            .contains("No recordings from 2027-01-01 on (2 on the device)."),
        "{}",
        run.out
    );
}

#[tokio::test(start_paused = true)]
async fn download_all_since_a_date() {
    let env = Env::with(two_recordings());
    env.run(&["download-all", "--since", LATER_DATE]).await.ok();
    assert_eq!(
        files_below(&env.output()),
        [
            format!("{LATER_DATE}/{LATER}.mp3"),
            format!("{LATER_DATE}/{LATER}.mp3.json")
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn download_all_never_writes_a_failed_download_and_goes_on() {
    let env = Env::with(two_recordings());
    // Every attempt at the first recording drops the link.
    env.pocket()
        .faults(|f| f.drop_link_after.extend([2000, 2000, 2000]));
    let run = env.run(&["download-all", "--json"]).await.failed(1);
    let value = run.json();
    assert_eq!(value["downloads"]["saved"].as_array().unwrap().len(), 1);
    assert_eq!(value["downloads"]["failed"][0]["name"], NAME);
    assert!(!env.recording_path(DATE, NAME).exists());
    assert!(env.recording_path(LATER_DATE, LATER).exists());
}

#[tokio::test(start_paused = true)]
async fn download_all_survives_a_dropped_link_by_retrying() {
    let env = Env::with(two_recordings());
    env.pocket().faults(|f| f.drop_link_after.push_back(2000));
    let run = env.run(&["download-all"]).await.ok();
    assert!(run.err.contains("attempt 1"), "{}", run.err);
    assert_eq!(
        std::fs::read(env.recording_path(DATE, NAME)).unwrap(),
        audio_of(env.pocket(), DATE, NAME)
    );
}

#[tokio::test(start_paused = true)]
async fn download_all_with_delete_after_clears_what_was_saved() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["download-all", "--delete-after", "--json"])
        .await
        .ok();
    assert_eq!(run.json()["deleted"]["deleted"], 2);
    assert_eq!(env.pocket().recording_ids(), NONE);
}

#[tokio::test(start_paused = true)]
async fn download_all_delete_after_keeps_what_failed() {
    let env = Env::with(two_recordings());
    env.pocket()
        .faults(|f| f.drop_link_after.extend([2000, 2000, 2000]));
    env.run(&["download-all", "--delete-after"]).await.failed(1);
    assert_eq!(env.pocket().recording_ids(), [format!("{DATE}/{NAME}")]);
}

#[tokio::test(start_paused = true)]
async fn an_unannounced_download_is_kept_unverified_and_fetched_again() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 2));
    env.pocket().faults(|f| f.unannounced_transfers = 3);
    let run = env.run(&["download-all"]).await.ok();
    assert!(run.text().contains("not verified"), "{}", run.text());
    assert!(
        !Sidecar::read(&env.recording_path(DATE, NAME))
            .unwrap()
            .verified
    );

    let run = env.run(&["download-all"]).await.ok();
    assert!(
        run.out.contains("1 recording(s) to download"),
        "{}",
        run.out
    );
    assert!(
        Sidecar::read(&env.recording_path(DATE, NAME))
            .unwrap()
            .verified
    );
}

#[tokio::test(start_paused = true)]
async fn watch_downloads_new_recordings_until_stopped() {
    let mut env = Env::with(two_recordings());
    env.sim.interrupt_after = Some(Duration::from_secs(90));
    let run = env.run(&["watch", "--interval", "30"]).await.ok();
    assert!(run.out.contains("Watching for"), "{}", run.out);
    assert!(run.err.contains("stopped"), "{}", run.err);
    assert!(env.recording_path(DATE, NAME).exists());
    assert!(env.recording_path(LATER_DATE, LATER).exists());
}

#[tokio::test(start_paused = true)]
async fn watch_rejects_a_bad_interval() {
    let env = Env::new();
    env.run(&["watch", "--interval", "0"]).await.failed(1);
}

#[tokio::test]
async fn exec_runs_after_each_saved_recording() {
    let env = Env::with(two_recordings());
    let log = env.dir.path().join("hook.log");
    let command = if cfg!(windows) {
        format!(
            "(echo %POCKET_DATE% %POCKET_TIMESTAMP% %POCKET_VERIFIED% %POCKET_TRANSPORT% %POCKET_DURATION_S%)>>\"{}\"",
            log.display()
        )
    } else {
        format!(
            "echo \"$POCKET_DATE $POCKET_TIMESTAMP $POCKET_VERIFIED $POCKET_TRANSPORT $POCKET_DURATION_S\" >> '{}'",
            log.display()
        )
    };
    let run = env
        .run(&["download-all", "--json", "--exec", &command])
        .await
        .ok();
    run.json();
    let mut lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            format!("{DATE} {NAME} 1 ble 3"),
            format!("{LATER_DATE} {LATER} 1 ble 2")
        ]
    );
}

#[tokio::test]
async fn a_failing_exec_does_not_fail_the_run() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 1));
    let run = env
        .run(&[
            "download",
            "--date",
            DATE,
            "--timestamp",
            NAME,
            "--exec",
            "exit 3",
        ])
        .await
        .ok();
    assert!(run.err.contains("--exec failed"), "{}", run.err);
}
