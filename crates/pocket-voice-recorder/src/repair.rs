//! Removing firmware 1.8.9's duplicated notifications from recordings saved before the
//! fix (upstream #42).
//!
//! Firmware 1.8.9 sends the short notification that closes every 4096-byte block twice.
//! Downloads that kept both copies have a repeated 192-byte fragment about every 4 KB,
//! which breaks the MP3 frame chain (ffmpeg: "Header missing") and ticks about once a
//! second. This crate's downloads drop the duplicates as they arrive
//! ([`BlockDeduper`](crate::BlockDeduper)); this module repairs files saved by tools that
//! did not.
//!
//! The repair walks the frame chain. Where it breaks, it looks just before the break for
//! 192 bytes that repeat the 192 before them and whose removal lets the chain run on.
//! Only then is anything cut, so a quiet passage, whose bytes repeat too, is left alone
//! unless the chain is broken right there.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::store::{Sidecar, sha256_hex};

/// The size of a duplicated notification.
pub const DUPLICATE_SIZE: usize = 192;

/// Frames that must follow a header for it to count as the real thing.
const CONFIRM_FRAMES: usize = 3;

/// How far past a cut the chain is followed to accept it: eight of the longest frames.
const LOOKAHEAD: usize = 8 * 1441;

/// The suffix of the original kept next to a repaired file.
pub const BACKUP_SUFFIX: &str = ".orig";

/// kbit/s for bitrate indexes 1..=14, by (MPEG-1, layer).
fn bitrates(mpeg1: bool, layer: u8) -> &'static [u32; 14] {
    match (mpeg1, layer) {
        (true, 1) => &[
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (true, 2) => &[
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (true, _) => &[
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (false, 1) => &[
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        (false, _) => &[8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    }
}

/// Hz for sample-rate indexes 0..=2, by version bits (3 = MPEG-1, 2 = MPEG-2, 0 = 2.5).
fn sample_rates(version: u8) -> [u32; 3] {
    match version {
        3 => [44100, 48000, 32000],
        2 => [22050, 24000, 16000],
        _ => [11025, 12000, 8000],
    }
}

/// The length of the MPEG audio frame starting with `header` (at least 4 bytes), or
/// `None` if it is not a valid frame header.
pub fn frame_length(header: &[u8]) -> Option<usize> {
    let &[b0, b1, b2, ..] = header else {
        return None;
    };
    if header.len() < 4 || b0 != 0xff || b1 & 0xe0 != 0xe0 {
        return None;
    }
    let version = (b1 >> 3) & 3;
    let layer = 4 - ((b1 >> 1) & 3);
    let bitrate_index = usize::from(b2 >> 4);
    let rate_index = usize::from((b2 >> 2) & 3);
    if version == 1 || layer == 4 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    let bitrate = bitrates(mpeg1, layer)[bitrate_index - 1] * 1000;
    let sample_rate = sample_rates(version)[rate_index];
    let padding = u32::from((b2 >> 1) & 1);
    let length = match layer {
        1 => (12 * bitrate / sample_rate + padding) * 4,
        3 if !mpeg1 => 72 * bitrate / sample_rate + padding,
        _ => 144 * bitrate / sample_rate + padding,
    };
    Some(length as usize)
}

/// What [`remove_duplicates`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repair {
    /// The repaired data (the input, if nothing was cut).
    pub data: Vec<u8>,
    /// Duplicates cut out.
    pub removed: usize,
    /// Chain breaks that were not duplicates, left as they were.
    pub unrepaired: usize,
}

impl Repair {
    /// Whether anything was cut.
    pub fn changed(&self) -> bool {
        self.removed > 0
    }
}

/// Frame-chain checks that stay with the stream's own format, so a stray `0xFFF` that
/// happens to parse as some other kind of frame does not count.
struct Stream {
    /// Version, layer and CRC flag (byte 1) and sample rate (byte 2).
    key: (u8, u8),
}

impl Stream {
    fn new(data: &[u8], first: usize) -> Self {
        Self {
            key: (data[first + 1], data[first + 2] & 0x0c),
        }
    }

    fn length(&self, view: &[u8], pos: usize) -> Option<usize> {
        let header = view.get(pos..pos + 4)?;
        if (header[1], header[2] & 0x0c) != self.key {
            return None;
        }
        frame_length(header).filter(|&n| n > 0)
    }

    /// `frames` valid frames from `pos`, or valid ones up to the end.
    fn chain_ok(&self, view: &[u8], mut pos: usize, frames: usize) -> bool {
        for _ in 0..frames {
            if view.len().saturating_sub(pos) < 4 {
                return true;
            }
            let Some(n) = self.length(view, pos) else {
                return false;
            };
            pos += n;
        }
        true
    }

    /// True if the chain from the start of `view` crosses `cut` and keeps going, or
    /// reaches `cut` exactly where `view` ends (a duplicate at the very end of the file).
    fn runs_past(&self, view: &[u8], cut: usize) -> bool {
        let mut pos = 0;
        while pos <= cut {
            if pos == cut && cut == view.len() {
                return true;
            }
            let Some(n) = self.length(view, pos) else {
                return false;
            };
            pos += n;
        }
        self.chain_ok(view, pos, CONFIRM_FRAMES)
    }

    fn resync(&self, data: &[u8], from: usize) -> Option<usize> {
        sync_candidates(data, from).find(|&pos| {
            self.length(data, pos).is_some() && self.chain_ok(data, pos, CONFIRM_FRAMES)
        })
    }
}

/// Every position of a `0xFF` byte from `from` on.
fn sync_candidates(data: &[u8], from: usize) -> impl Iterator<Item = usize> + '_ {
    data.iter()
        .enumerate()
        .skip(from)
        .filter(|&(_, &b)| b == 0xff)
        .map(|(pos, _)| pos)
}

fn first_frame(data: &[u8]) -> Option<usize> {
    sync_candidates(data, 0).find(|&pos| {
        let header = &data[pos..data.len().min(pos + 4)];
        frame_length(header).is_some_and(|n| n > 0)
            && Stream::new(data, pos).chain_ok(data, pos, CONFIRM_FRAMES)
    })
}

/// `data` with the duplicated notifications cut out (see the module docs).
///
/// Bytes before the first frame and after the last are kept as they are, and a file
/// without duplicates comes back unchanged.
pub fn remove_duplicates(data: &[u8]) -> Repair {
    remove_duplicates_of_size(data, DUPLICATE_SIZE)
}

fn remove_duplicates_of_size(data: &[u8], size: usize) -> Repair {
    let unchanged = |unrepaired| Repair {
        data: data.to_vec(),
        removed: 0,
        unrepaired,
    };
    let Some(first) = first_frame(data) else {
        return unchanged(0);
    };
    let stream = Stream::new(data, first);
    let end = data.len();

    let mut cuts = Vec::new();
    // Frame starts since the last cut.
    let mut starts = Vec::new();
    let mut unrepaired = 0;
    let mut pos = first;
    // Nothing before this may be cut again.
    let mut floor = 0;
    while pos + 4 <= end {
        if let Some(n) = stream.length(data, pos) {
            starts.push(pos);
            pos += n;
            continue;
        }
        if let Some(y) = find_duplicate(&stream, data, pos, &starts, floor, size) {
            cuts.push(y);
            floor = y + size;
            starts.retain(|&s| s < y);
            pos += size;
            continue;
        }
        // A break that is not a duplicate: leave it, pick the chain up again.
        unrepaired += 1;
        let Some(next) = stream.resync(data, pos + 1) else {
            break;
        };
        starts.clear();
        pos = next;
    }

    if cuts.is_empty() {
        return unchanged(unrepaired);
    }
    let mut repaired = Vec::with_capacity(data.len() - cuts.len() * size);
    let mut last = 0;
    for &y in &cuts {
        repaired.extend_from_slice(&data[last..y]);
        last = y + size;
    }
    repaired.extend_from_slice(&data[last..]);
    Repair {
        data: repaired,
        removed: cuts.len(),
        unrepaired,
    }
}

/// Where the duplicate that broke the chain at `pos` starts.
///
/// The duplicate went in somewhere inside the last frame before the break (or the last
/// few, if its copy happened to hold frame-shaped bytes), or inside the 4-byte header at
/// the break itself. The nearest candidate that repeats the bytes before it and lets the
/// chain run from a frame before it through the cut wins. Neighbouring candidates that
/// both repeat leave the same bytes behind, so which of them is cut does not matter.
fn find_duplicate(
    stream: &Stream,
    data: &[u8],
    pos: usize,
    starts: &[usize],
    floor: usize,
    size: usize,
) -> Option<usize> {
    let recent = *starts.get(starts.len().saturating_sub(4))?;
    let lowest = (floor + size).max(size).max(recent + 1);
    (lowest..=pos + 3).rev().find(|&y| {
        let Some(copy) = data.get(y..y + size) else {
            return false;
        };
        if copy != &data[y - size..y] {
            return false;
        }
        let Some(&anchor) = starts.iter().rev().find(|&&s| s < y) else {
            return false;
        };
        let after = &data[y + size..data.len().min(y + size + LOOKAHEAD)];
        let view = [&data[anchor..y], after].concat();
        stream.runs_past(&view, y - anchor)
    })
}

/// [`repair_file`]'s choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairOptions {
    /// Write the repaired file; without it, only report.
    pub write: bool,
    /// Keep the original as `<name>.orig`.
    pub backup: bool,
}

impl Default for RepairOptions {
    fn default() -> Self {
        Self {
            write: true,
            backup: true,
        }
    }
}

/// Removes the duplicates from the recording at `path`.
///
/// A changed file is replaced through a `.part` file, and the original kept next to it as
/// `<name>.orig` (unless `backup` is off, or an `.orig` from an earlier repair is already
/// there: that one is the real original). If the file still is what its download wrote,
/// its [`Sidecar`] moves to the new size and checksum, so the device copy can still be
/// deleted once it is safely downloaded.
pub fn repair_file(path: &Path, options: RepairOptions) -> io::Result<Repair> {
    let original = fs::read(path)?;
    let repair = remove_duplicates(&original);
    if !(options.write && repair.changed()) {
        return Ok(repair);
    }
    if options.backup {
        let backup = with_suffix(path, BACKUP_SUFFIX);
        if !backup.try_exists()? {
            write_whole(&backup, &original)?;
        }
    }
    write_whole(path, &repair.data)?;
    if let Some(mut sidecar) = Sidecar::read(path)
        && sidecar.size == original.len() as u64
        && sidecar.sha256 == sha256_hex(&original)
    {
        sidecar.size = repair.data.len() as u64;
        sidecar.sha256 = sha256_hex(&repair.data);
        sidecar
            .write(path)
            .map_err(|e| io::Error::other(e.to_string()))?;
    }
    Ok(repair)
}

/// Writes `path` through a `.part` file, so that it is never seen half-written.
fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    let partial = with_suffix(path, ".part");
    let written = fs::File::create(&partial)
        .and_then(|mut file| {
            io::Write::write_all(&mut file, data)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&partial, path));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Via, save_recording};
    use crate::types::{Recording, RecordingId};

    /// MPEG-2 layer III, 32 kbit/s, 16 kHz: 144 bytes.
    const HEADER: [u8; 4] = [0xff, 0xf3, 0x48, 0xc4];

    /// Frames as the Pocket writes them. Payload bytes stay below 0xFF so no header turns
    /// up by chance; frames from `silent_from` on are identical, as in a quiet passage.
    fn mp3(frames: usize, silent_from: Option<usize>) -> Vec<u8> {
        mp3_seeded(frames, silent_from, 0x2545_f491)
    }

    fn mp3_seeded(frames: usize, silent_from: Option<usize>, seed: u32) -> Vec<u8> {
        let mut state = seed.max(1);
        let mut out = Vec::new();
        for i in 0..frames {
            out.extend_from_slice(&HEADER);
            if silent_from.is_some_and(|from| i >= from) {
                out.extend_from_slice(&[0; 140]);
            } else {
                out.extend((0..140).map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state % 255) as u8
                }));
            }
        }
        out
    }

    /// What a download on firmware 1.8.9 saved before the fix: the last 192 bytes of
    /// every full 4096-byte block twice.
    fn duplicated(audio: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for block in audio.chunks(4096) {
            out.extend_from_slice(block);
            if block.len() == 4096 {
                out.extend_from_slice(&block[block.len() - 192..]);
            }
        }
        out
    }

    fn clean() -> Vec<u8> {
        mp3(300, Some(150))
    }

    #[test]
    fn frame_lengths() {
        assert_eq!(frame_length(&HEADER), Some(144));
        assert_eq!(
            frame_length(&[0xff, 0xfb, 0x90, 0xc4]),
            Some(417),
            "MPEG-1 128k 44.1k"
        );
        assert_eq!(frame_length(&[0xff, 0xfb, 0x92, 0xc4]), Some(418), "padded");
        assert_eq!(
            frame_length(&[0xff, 0xf3, 0xf8, 0xc4]),
            None,
            "bad bitrate index"
        );
        assert_eq!(frame_length(&[0x00, 0xf3, 0x48, 0xc4]), None);
        assert_eq!(frame_length(&[0xff, 0xf3, 0x48]), None);
    }

    #[test]
    fn duplicates_are_removed_through_silence_too() {
        let clean = clean();
        let repair = remove_duplicates(&duplicated(&clean));
        assert_eq!(repair.data, clean);
        assert_eq!(repair.removed, clean.len() / 4096);
        assert_eq!(repair.unrepaired, 0);
    }

    #[test]
    fn a_healthy_file_is_left_alone() {
        for audio in [clean(), mp3(200, Some(0))] {
            let repair = remove_duplicates(&audio);
            assert_eq!(repair.data, audio);
            assert!(!repair.changed());
        }
    }

    #[test]
    fn bytes_before_the_first_frame_are_kept() {
        let mut audio = vec![1, 2, 3];
        audio.extend(clean());
        assert_eq!(remove_duplicates(&duplicated(&audio)).data, audio);
    }

    #[test]
    fn not_mp3_is_left_alone() {
        let junk: Vec<u8> = (0..40).flat_map(|_| 0..250u8).collect();
        assert_eq!(remove_duplicates(&junk).data, junk);
    }

    #[test]
    fn a_break_that_is_not_a_duplicate_is_left() {
        let clean = clean();
        let damaged = [&clean[..1000], &[0; 50], &clean[1000..]].concat();
        let repair = remove_duplicates(&damaged);
        assert_eq!(repair.data, damaged);
        assert_eq!(repair.unrepaired, 1);
    }

    #[test]
    fn a_duplicate_at_the_very_end_is_removed() {
        // 256 frames of 144 bytes end exactly on a block boundary, so the last block's
        // duplicate is the last thing in the file. Upstream leaves it (a divergence).
        let audio = mp3(256, None);
        assert_eq!(audio.len() % 4096, 0);
        let repair = remove_duplicates(&duplicated(&audio));
        assert_eq!(repair.removed, audio.len() / 4096);
        assert_eq!(repair.data, audio);
    }

    #[test]
    fn the_simulators_audio_round_trips() {
        let audio = crate::sim::mp3_audio(30);
        assert_eq!(remove_duplicates(&duplicated(&audio)).data, audio);
    }

    fn saved(dir: &Path, data: &[u8], verified: bool) -> PathBuf {
        let path = dir.join("20261003090502.mp3");
        let recording = Recording::new(
            RecordingId::parse("2026-10-03", "20261003090502").unwrap(),
            60,
        );
        save_recording(&path, &recording, data, verified, Via::Ble).unwrap();
        path
    }

    #[test]
    fn repair_keeps_the_original_and_moves_the_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let (clean, broken) = (clean(), duplicated(&clean()));
        let path = saved(dir.path(), &broken, true);
        assert!(
            repair_file(&path, RepairOptions::default())
                .unwrap()
                .changed()
        );
        assert_eq!(fs::read(&path).unwrap(), clean);
        let orig = with_suffix(&path, BACKUP_SUFFIX);
        assert_eq!(fs::read(&orig).unwrap(), broken);
        let sidecar = Sidecar::read(&path).unwrap();
        assert_eq!(sidecar.size, clean.len() as u64);
        assert_eq!(sidecar.sha256, sha256_hex(&clean));
        assert!(sidecar.verified);

        // A second run finds nothing, and keeps the real original.
        assert!(
            !repair_file(&path, RepairOptions::default())
                .unwrap()
                .changed()
        );
        assert_eq!(fs::read(&orig).unwrap(), broken);
    }

    #[test]
    fn an_unverified_sidecar_stays_unverified() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path(), &duplicated(&clean()), false);
        let options = RepairOptions {
            write: true,
            backup: false,
        };
        repair_file(&path, options).unwrap();
        assert!(!Sidecar::read(&path).unwrap().verified);
        assert!(!with_suffix(&path, BACKUP_SUFFIX).exists());
    }

    #[test]
    fn a_sidecar_of_other_content_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let broken = duplicated(&clean());
        let path = saved(dir.path(), &broken, true);
        let mut tampered = broken.clone();
        tampered[10] ^= 1;
        fs::write(&path, &tampered).unwrap();
        repair_file(&path, RepairOptions::default()).unwrap();
        assert_eq!(Sidecar::read(&path).unwrap().size, broken.len() as u64);
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let broken = duplicated(&clean());
        let path = saved(dir.path(), &broken, true);
        let options = RepairOptions {
            write: false,
            backup: true,
        };
        assert!(repair_file(&path, options).unwrap().changed());
        assert_eq!(fs::read(&path).unwrap(), broken);
        assert_eq!(Sidecar::read(&path).unwrap().size, broken.len() as u64);
        assert!(!with_suffix(&path, BACKUP_SUFFIX).exists());
    }

    proptest::proptest! {
        #[test]
        fn any_duplicated_recording_round_trips(
            frames in 1usize..400,
            silent_from in proptest::option::of(0usize..400),
            seed: u32,
            lead in proptest::collection::vec(0u8..0xff, 0..4),
        ) {
            let audio = [lead, mp3_seeded(frames, silent_from, seed)].concat();
            let repair = remove_duplicates(&duplicated(&audio));
            proptest::prop_assert_eq!(repair.removed, audio.len() / 4096);
            proptest::prop_assert!(repair.data == audio);
            proptest::prop_assert_eq!(remove_duplicates(&audio).data, audio);
        }
    }

    #[test]
    fn a_write_that_fails_leaves_the_file_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        fs::write(&path, b"original").unwrap();
        fs::create_dir(dir.path().join("a.mp3.part")).unwrap();
        assert!(write_whole(&path, b"new").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }
}
