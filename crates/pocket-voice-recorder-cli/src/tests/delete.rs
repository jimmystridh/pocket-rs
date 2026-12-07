//! delete.

use pocket_voice_recorder::sim::SimulatedPocket;

use super::{DATE, Env, LATER, LATER_DATE, NAME, NONE, No, OTHER, Yes, two_recordings};

#[tokio::test(start_paused = true)]
async fn delete_one_after_asking() {
    let env = Env::with(two_recordings());
    let run = env
        .answering(&["delete", "--date", DATE, "--timestamp", NAME], [Yes])
        .await
        .ok();
    assert_eq!(run.asked.len(), 1);
    assert!(run.asked[0].contains(&format!("{DATE}/{NAME}")));
    assert!(
        run.out.contains("Deleted") || run.err.contains("Deleted"),
        "{}",
        run.text()
    );
    assert_eq!(
        env.pocket().recording_ids(),
        [format!("{LATER_DATE}/{LATER}")]
    );
}

#[tokio::test(start_paused = true)]
async fn declining_deletes_nothing() {
    let env = Env::with(two_recordings());
    env.answering(&["delete", "--date", DATE, "--timestamp", NAME], [No])
        .await
        .failed(1);
    assert_eq!(env.pocket().recording_ids().len(), 2);
    assert_eq!(env.pocket().commands(), NONE);
}

#[tokio::test(start_paused = true)]
async fn delete_one_that_is_not_there() {
    let env = Env::with(two_recordings());
    let run = env
        .run(&["delete", "--date", DATE, "--timestamp", OTHER, "--yes"])
        .await
        .failed(1);
    assert!(run.text().contains("not on the device"), "{}", run.text());
    assert_eq!(env.pocket().recording_ids().len(), 2);
}

#[tokio::test]
async fn delete_rejects_bad_arguments() {
    let env = Env::with(two_recordings());
    env.run(&["delete"]).await.failed(2);
    env.run(&["delete", "--date", DATE]).await.failed(2);
    env.run(&[
        "delete",
        "--downloaded",
        "--date",
        DATE,
        "--timestamp",
        NAME,
    ])
    .await
    .failed(2);
    env.run(&[
        "delete",
        "--since",
        DATE,
        "--date",
        DATE,
        "--timestamp",
        NAME,
    ])
    .await
    .failed(2);
    let run = env
        .run(&["delete", "--date", "a/b", "--timestamp", NAME, "--yes"])
        .await
        .failed(1);
    assert!(run.err.contains("plain identifiers"));
    assert_eq!(env.pocket().commands(), NONE);
}

#[tokio::test(start_paused = true)]
async fn delete_downloaded_keeps_everything_without_a_verified_copy() {
    let env = Env::with(two_recordings());
    env.run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    let run = env
        .answering(&["delete", "--downloaded", "--json"], [Yes])
        .await
        .ok();
    assert!(
        run.asked[0].contains("Delete these 1 recording(s)"),
        "{:?}",
        run.asked
    );
    assert!(
        run.err.contains(&format!("keeping {LATER_DATE}/{LATER}")),
        "{}",
        run.err
    );
    assert_eq!(run.json()["deleted"], 1);
    assert_eq!(
        env.pocket().recording_ids(),
        [format!("{LATER_DATE}/{LATER}")]
    );
}

#[tokio::test(start_paused = true)]
async fn delete_downloaded_with_nothing_to_delete() {
    let env = Env::with(two_recordings());
    let run = env.run(&["delete", "--downloaded"]).await.ok();
    assert!(run.err.contains("Nothing to delete."), "{}", run.err);
    assert_eq!(run.asked, NONE);
}

#[tokio::test(start_paused = true)]
async fn delete_downloaded_keeps_a_recording_that_grew() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 2));
    env.run(&["download-all"]).await.ok();
    // Still recording: the device now lists it longer than the copy.
    let longer = [env.pocket().recording(DATE, NAME).unwrap(), vec![0; 8000]].concat();
    env.pocket().add_recording(DATE, NAME, longer);
    let run = env.run(&["delete", "--downloaded", "--yes"]).await.ok();
    assert!(run.err.contains("keeping"), "{}", run.err);
    assert_eq!(env.pocket().recording_ids().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_delete_is_reported_and_fails_the_run() {
    let env = Env::with(two_recordings());
    env.pocket().faults(|f| f.ignored_deletes = 1);
    let run = env
        .run(&["delete", "--date", DATE, "--timestamp", NAME, "--yes"])
        .await
        .failed(1);
    assert!(run.text().contains("still on the device"), "{}", run.text());
}

#[tokio::test(start_paused = true)]
async fn a_delete_that_cannot_be_confirmed_fails_the_run() {
    let env = Env::with(two_recordings());
    env.run(&["download", "--date", DATE, "--timestamp", NAME])
        .await
        .ok();
    env.pocket().faults(|f| {
        f.complete_listings_first = 1;
        f.truncated_listings = 100;
    });
    let run = env
        .run(&["delete", "--date", DATE, "--timestamp", NAME, "--yes"])
        .await
        .failed(1);
    assert!(run.err.contains("could not confirm that"), "{}", run.text());
}

#[tokio::test(start_paused = true)]
async fn a_downloaded_pass_that_cannot_confirm_counts_nothing_as_deleted() {
    let env = Env::with(SimulatedPocket::new().with_recording(DATE, NAME, 3));
    env.run(&["download-all"]).await.ok();
    env.pocket().faults(|f| {
        // One listing to find what is downloaded, one to check before deleting.
        f.complete_listings_first = 2;
        f.truncated_listings = 100;
    });
    let run = env
        .run(&["delete", "--downloaded", "--yes"])
        .await
        .failed(1);
    assert!(run.err.contains("could not confirm that"), "{}", run.text());
    assert!(
        run.text().contains("0 of 1 recording(s) deleted"),
        "{}",
        run.text()
    );
}

#[tokio::test(start_paused = true)]
async fn delete_downloaded_asks_first() {
    let env = Env::with(two_recordings());
    env.run(&["download-all"]).await.ok();
    let run = env
        .answering(&["delete", "--downloaded"], [No])
        .await
        .failed(1);
    assert_eq!(run.asked.len(), 1);
    assert_eq!(env.pocket().recording_ids().len(), 2);
    assert!(
        env.pocket()
            .commands()
            .iter()
            .all(|c| !c.starts_with("APP&D&")),
        "{:?}",
        env.pocket().commands()
    );
}

#[tokio::test(start_paused = true)]
async fn a_delete_pass_that_cannot_connect_says_what_to_do() {
    let env = Env::with(two_recordings());
    env.run(&["download-all"]).await.ok();
    env.pocket().faults(|f| f.failed_connects = 10);
    let run = env
        .run(&["delete", "--downloaded", "--yes"])
        .await
        .failed(1);
    assert!(
        run.err.contains("pocket delete --downloaded"),
        "{}",
        run.err
    );
    assert_eq!(env.pocket().recording_ids().len(), 2);
}
