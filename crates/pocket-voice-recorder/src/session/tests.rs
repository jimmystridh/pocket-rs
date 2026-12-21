use std::time::Duration;

use super::*;
use crate::sim::{SimulatedPocket, mp3_audio};
use crate::types::RecordingId;

fn key() -> SessionKey {
    SimulatedPocket::KEY.parse().unwrap()
}

async fn pocket(sim: &SimulatedPocket) -> Pocket<crate::sim::SimLink> {
    Pocket::connect(sim, SimulatedPocket::ADDRESS, &key())
        .await
        .unwrap()
}

fn rec(date: &str, name: &str, duration_s: u32) -> Recording {
    Recording::new(RecordingId::parse(date, name).unwrap(), duration_s)
}

#[tokio::test(start_paused = true)]
async fn authenticate_is_true_only_for_ok() {
    let sim = SimulatedPocket::new();
    let pocket = pocket(&sim).await;
    assert!(pocket.is_connected());
    pocket.close().await;
    assert!(!sim.is_connected());

    let wrong: SessionKey = "WRONGKEY00000000".parse().unwrap();
    let connection = Connection::open(&sim, SimulatedPocket::ADDRESS)
        .await
        .unwrap();
    assert!(matches!(
        connection.authenticate(&wrong).await,
        Err(Error::KeyRejected)
    ));
    assert!(
        !sim.is_connected(),
        "the device drops the connection after SK&ERR"
    );
}

#[tokio::test(start_paused = true)]
async fn login_tells_a_refusal_from_no_answer() {
    let sim = SimulatedPocket::new();
    sim.faults(|f| f.silent_logins = 1);
    let connection = Connection::open(&sim, SimulatedPocket::ADDRESS)
        .await
        .unwrap();
    let LoginOutcome::NoAnswer(connection) = connection.login(&key()).await.unwrap() else {
        panic!("expected no answer");
    };
    assert!(matches!(
        connection.login(&key()).await.unwrap(),
        LoginOutcome::Accepted(_)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_reset_device_takes_the_first_key_then_drops_the_link() {
    let sim = SimulatedPocket::new().reset();
    let new_key = SessionKey::generate();
    let connection = Connection::open(&sim, SimulatedPocket::ADDRESS)
        .await
        .unwrap();
    let LoginOutcome::Accepted(pocket) = connection.login(&new_key).await.unwrap() else {
        panic!("a reset device takes the first key");
    };
    assert_eq!(sim.key().as_deref(), Some(new_key.expose()));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!pocket.is_connected());
}

#[tokio::test(start_paused = true)]
async fn status_reads_every_field() {
    let sim = SimulatedPocket::new().with_battery(58);
    let pocket = pocket(&sim).await;
    let status = pocket.status().await.unwrap();
    assert_eq!(status.battery, Some(58));
    assert_eq!(status.firmware, Some(Firmware::new("1.8.9")));
    assert_eq!(
        status.storage,
        Some(Storage {
            free_mb: 60_846,
            total_mb: 61_032
        })
    );
    assert_eq!(status.state, Some(DeviceState::Idle));
    assert_eq!(pocket.mac().await.unwrap(), "A1B2C3D4E5F6");
    assert_eq!(pocket.wifi_firmware().await.unwrap(), "V9");
}

#[tokio::test(start_paused = true)]
async fn set_time_sends_utc() {
    let sim = SimulatedPocket::new();
    let pocket = pocket(&sim).await;
    let when: Timestamp = "2026-10-03T14:32:16-04:00".parse().unwrap();
    pocket.set_time(when).await.unwrap();
    assert_eq!(sim.clock().as_deref(), Some("20261003183216"));
}

#[tokio::test(start_paused = true)]
async fn usb_mode_is_read_and_switched() {
    let sim = SimulatedPocket::new();
    let pocket = pocket(&sim).await;
    assert_eq!(pocket.usb().await.unwrap(), Some(false));
    assert_eq!(pocket.set_usb(true).await.unwrap(), Some(true));
    assert!(sim.usb());
    assert!(sim.commands().contains(&"APP&USB&1".to_owned()));
    assert!(sim.commands().contains(&"APP&GET&USB".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_command_nobody_answers_is_a_no_reply_error() {
    let sim = SimulatedPocket::new();
    let pocket = pocket(&sim).await;
    sim.drop_link();
    tokio::task::yield_now().await;
    assert!(matches!(pocket.battery().await, Err(Error::Disconnected)));
}

#[tokio::test(start_paused = true)]
async fn list_all_recordings_is_in_time_order() {
    let sim = SimulatedPocket::new()
        .with_recording("2026-10-02", "20261002220000", 1)
        .with_recording("2026-10-02", "PH261002211958", 1)
        .with_recording("2026-10-01", "20261001230000", 2)
        .with_recording("2026-10-02", "20261002080000", 1);
    let pocket = pocket(&sim).await;
    let names: Vec<String> = pocket
        .recordings()
        .await
        .unwrap()
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    assert_eq!(
        names,
        [
            "2026-10-01/20261001230000",
            "2026-10-02/20261002080000",
            "2026-10-02/PH261002211958",
            "2026-10-02/20261002220000"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn list_dates_drops_traversal_names() {
    let sim = SimulatedPocket::new().with_recording("2026-10-01", "20261001230000", 1);
    sim.add_recording_listed_as("..", "x", vec![1], 1);
    let pocket = pocket(&sim).await;
    let dates = pocket.list_dates().await.unwrap();
    assert_eq!(dates, ["2026-10-01".parse::<RecordingDate>().unwrap()]);
}

#[tokio::test(start_paused = true)]
async fn listings_survive_repeated_notifications() {
    let sim = SimulatedPocket::new()
        .with_recording("2026-10-03", "20261003081846", 1)
        .with_recording("2026-10-03", "20261003090502", 2);
    sim.faults(|f| f.reply_copies = 4);
    let pocket = pocket(&sim).await;
    let listing = pocket.list(&"2026-10-03".parse().unwrap()).await.unwrap();
    assert!(listing.complete);
    assert_eq!(listing.recordings.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_late_listing_is_asked_for_again_after_a_pause() {
    let sim = SimulatedPocket::new().with_recording("2026-10-03", "20261003090502", 2);
    sim.faults(|f| f.truncated_listings = 1);
    let pocket = pocket(&sim).await;
    let date: RecordingDate = "2026-10-03".parse().unwrap();
    let started = Instant::now();
    let listed = pocket.list_complete(&date, 2).await.unwrap().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(started.elapsed() >= pocket.timing().listing_retry_pause);
    let lists = sim
        .commands()
        .iter()
        .filter(|c| c.starts_with("APP&LIST&"))
        .count();
    assert_eq!(lists, 2);

    sim.faults(|f| f.truncated_listings = 2);
    assert_eq!(pocket.list_complete(&date, 2).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn delete_sends_command_and_checks_listing() {
    let sim = SimulatedPocket::new()
        .with_recording("2026-10-03", "20261003081846", 1)
        .with_recording("2026-10-03", "20261003090502", 2);
    let pocket = pocket(&sim).await;
    let (outcome, remaining) = pocket
        .delete_and_list(&rec("2026-10-03", "20261003081846", 1))
        .await
        .unwrap();
    assert_eq!(outcome, DeleteOutcome::Deleted);
    assert_eq!(remaining.unwrap().len(), 1);
    assert!(
        sim.commands()
            .contains(&"APP&D&2026-10-03&20261003081846".to_owned())
    );
    assert_eq!(sim.recording_ids(), ["2026-10-03/20261003090502"]);
}

#[tokio::test(start_paused = true)]
async fn delete_of_the_last_recording_of_a_date() {
    let sim = SimulatedPocket::new().with_recording("2026-10-03", "20261003090502", 2);
    let pocket = pocket(&sim).await;
    let outcome = pocket
        .delete(&rec("2026-10-03", "20261003090502", 2))
        .await
        .unwrap();
    assert_eq!(outcome, DeleteOutcome::Deleted);
}

#[tokio::test(start_paused = true)]
async fn delete_reports_a_recording_that_stayed() {
    let sim = SimulatedPocket::new().with_recording("2026-10-03", "20261003090502", 2);
    sim.faults(|f| f.ignored_deletes = 1);
    let pocket = pocket(&sim).await;
    let outcome = pocket
        .delete(&rec("2026-10-03", "20261003090502", 2))
        .await
        .unwrap();
    assert_eq!(outcome, DeleteOutcome::StillListed);
}

#[tokio::test(start_paused = true)]
async fn delete_without_a_complete_listing_is_unconfirmed() {
    let sim = SimulatedPocket::new().with_recording("2026-10-03", "20261003090502", 2);
    sim.faults(|f| f.truncated_listings = 2);
    let pocket = pocket(&sim).await;
    let outcome = pocket
        .delete(&rec("2026-10-03", "20261003090502", 2))
        .await
        .unwrap();
    assert_eq!(outcome, DeleteOutcome::Unconfirmed);
}

#[tokio::test(start_paused = true)]
async fn wait_for_message_sees_replies_after_the_mark() {
    let sim = SimulatedPocket::new();
    let pocket = pocket(&sim).await;
    pocket.battery().await.unwrap();
    let mark = pocket.core.mark();
    let before = pocket
        .core
        .wait_for(mark, Duration::from_millis(10), |m| {
            matches!(m, Message::Battery(_)).then_some(())
        })
        .await;
    assert_eq!(before, None, "a reply before the mark is not seen");
    pocket.core.send(&Command::Battery).await.unwrap();
    let after = pocket
        .core
        .wait_for(mark, Duration::from_secs(1), |m| match m {
            Message::Battery(n) => Some(*n),
            _ => None,
        })
        .await;
    assert_eq!(after, Some(80));
}

#[tokio::test(start_paused = true)]
async fn download_ble_returns_the_file_and_its_announced_size() {
    let audio = mp3_audio(5);
    let sim = SimulatedPocket::new();
    sim.add_recording("2026-10-03", "20261003090502", audio.clone());
    let pocket = pocket(&sim).await;
    let mut updates = Vec::new();
    let transfer = pocket
        .download_ble(&rec("2026-10-03", "20261003090502", 5), |p| updates.push(p))
        .await
        .unwrap();
    assert_eq!(transfer.data, audio);
    assert_eq!(transfer.announced, Some(audio.len() as u64));
    assert!(transfer.is_verified());
    let last = updates.last().unwrap();
    assert_eq!(last.received, audio.len() as u64);
    assert_eq!(last.total, Some(audio.len() as u64));
}

#[tokio::test(start_paused = true)]
async fn download_ble_drops_the_firmware_1_8_9_duplicates_and_still_verifies() {
    let audio = mp3_audio(3);
    let sim = SimulatedPocket::new();
    sim.add_recording("2026-10-03", "20261003090502", audio.clone());
    sim.faults(|f| f.duplicate_block_tails = true);
    let pocket = pocket(&sim).await;
    let transfer = pocket
        .download_ble(&rec("2026-10-03", "20261003090502", 3), |_| {})
        .await
        .unwrap();
    assert_eq!(transfer.data, audio);
    assert_eq!(transfer.duplicate_bytes, 2 * 192);
    assert_eq!(transfer.received, audio.len() as u64 + 2 * 192);
}

#[tokio::test(start_paused = true)]
async fn download_ble_survives_disconnect() {
    let sim = SimulatedPocket::new();
    sim.add_recording("2026-10-03", "20261003090502", mp3_audio(5));
    sim.faults(|f| f.drop_link_after.push_back(4096));
    let pocket = pocket(&sim).await;
    let transfer = pocket
        .download_ble(&rec("2026-10-03", "20261003090502", 5), |_| {})
        .await
        .unwrap();
    assert!(transfer.link_lost);
    assert!(!transfer.is_complete());
    assert_eq!(transfer.data.len(), 4096);
    assert_eq!(transfer.announced, Some(20_000));
}

#[tokio::test(start_paused = true)]
async fn a_stalled_download_ends_after_the_stall_timeout() {
    let sim = SimulatedPocket::new();
    sim.add_recording("2026-10-03", "20261003090502", mp3_audio(5));
    sim.faults(|f| f.stall_after.push_back(8192));
    let pocket = pocket(&sim).await;
    let started = Instant::now();
    let transfer = pocket
        .download_ble(&rec("2026-10-03", "20261003090502", 5), |_| {})
        .await
        .unwrap();
    assert!(!transfer.is_complete());
    assert_eq!(transfer.received, 8192);
    assert!(started.elapsed() >= pocket.timing().transfer_stall);
    assert!(pocket.is_connected());
}

#[tokio::test(start_paused = true)]
async fn an_unannounced_transfer_ends_at_off_unverified() {
    let sim = SimulatedPocket::new();
    sim.add_recording("2026-10-03", "20261003090502", mp3_audio(2));
    sim.faults(|f| f.unannounced_transfers = 1);
    let pocket = pocket(&sim).await;
    let transfer = pocket
        .download_ble(&rec("2026-10-03", "20261003090502", 2), |_| {})
        .await
        .unwrap();
    assert_eq!(transfer.announced, None);
    assert_eq!(transfer.data.len(), 8000);
    assert!(transfer.is_complete());
    assert!(!transfer.is_verified());
}

#[tokio::test(start_paused = true)]
async fn a_dropped_session_lets_go_of_the_device() {
    let sim = SimulatedPocket::new();
    drop(pocket(&sim).await);
    tokio::task::yield_now().await;
    assert!(!sim.is_connected());
    pocket(&sim).await;
}

#[test]
fn audio_after_the_device_said_it_stopped_is_not_live() {
    let mailbox = Mailbox::new();
    let mut live = mailbox.listen().unwrap();
    let reply = |text: &str| LinkEvent::Reply(text.as_bytes().to_vec());
    let audio = |byte: u8| LinkEvent::Audio(vec![byte; 4]);

    mailbox.deliver(audio(1));
    mailbox.deliver(reply("MCU&STA&20261207222713"));
    mailbox.deliver(audio(2));
    mailbox.deliver(reply("MCU&PAU"));
    mailbox.deliver(audio(3));
    mailbox.deliver(reply("MCU&RESU"));
    mailbox.deliver(reply("MCU&STO"));
    // Another client's download, which the agent's hub passes on to every client.
    mailbox.deliver(audio(4));
    mailbox.deliver(reply("MCU&STA&20261207222900"));
    mailbox.deliver(audio(5));

    let heard: Vec<u8> = std::iter::from_fn(|| live.try_recv().ok())
        .map(|packet| packet[0])
        .collect();
    assert_eq!(
        heard,
        [1, 2, 3, 5],
        "before any state is known, and while paused (audio resumes before RESU), \
         audio is live; once the device has stopped, it is not"
    );
}

#[tokio::test(start_paused = true)]
async fn listing_everything_asks_again_after_an_answer_that_stops_short() {
    let sim = SimulatedPocket::new()
        .with_recording("2026-12-01", "20261201093000", 1)
        .with_recording("2026-12-02", "20261202093000", 1);
    let pocket = Pocket::connect(
        &sim,
        SimulatedPocket::ADDRESS,
        &SimulatedPocket::KEY.parse().unwrap(),
    )
    .await
    .unwrap();
    sim.faults(|f| {
        f.truncated_dates = 1;
        f.truncated_listings = 1;
    });
    assert_eq!(pocket.recordings().await.unwrap().len(), 2);
    let asked = |command: &str| sim.commands().iter().filter(|c| *c == command).count();
    assert_eq!(asked("APP&LIST_DIRS"), 2);
    assert_eq!(asked("APP&LIST&2026-12-01"), 2);
    assert_eq!(asked("APP&LIST&2026-12-02"), 1);
}

#[test]
fn a_long_connection_forgets_its_oldest_messages_but_not_the_count() {
    let mut log = Log::default();
    let push = |log: &mut Log, percent| {
        log.push(Received {
            at: Instant::now(),
            message: Message::Battery(percent),
        });
    };
    for _ in 0..LOG_LIMIT {
        push(&mut log, 1);
    }
    let mark = log.end();
    push(&mut log, 2);
    push(&mut log, 3);
    let (first, next) = log.next(mark).unwrap();
    assert_eq!(first.message, Message::Battery(2));
    let (second, end) = log.next(next).unwrap();
    assert_eq!(second.message, Message::Battery(3));
    assert_eq!(end, log.end());
    assert!(log.next(end).is_none());
    let (oldest, _) = log.next(Mark::START).unwrap();
    assert_eq!(oldest.message, Message::Battery(1));
    assert_eq!(log.kept.len(), LOG_LIMIT);
}
