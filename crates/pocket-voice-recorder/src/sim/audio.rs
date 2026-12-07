use crate::protocol::{BYTES_PER_SECOND, MP3_FRAME_HEADER};

/// The length of one frame of a Pocket recording (MPEG-2 layer III, 32 kbps, 16 kHz).
const FRAME_LEN: usize = 144;

/// `seconds` of audio shaped like a Pocket recording: a chain of 144-byte frames with
/// the device's header and deterministic, varied content, 4000 bytes per second.
pub fn mp3_audio(seconds: u32) -> Vec<u8> {
    let len = seconds as usize * BYTES_PER_SECOND as usize;
    let mut data = Vec::with_capacity(len);
    let mut seed: u32 = 0x2545_f491;
    while data.len() < len {
        data.extend_from_slice(&MP3_FRAME_HEADER);
        for _ in 4..FRAME_LEN {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // Never 0xff, so the content cannot be mistaken for a frame header.
            data.push((seed % 255) as u8);
        }
    }
    data.truncate(len);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_is_4000_bytes_a_second_of_frames() {
        let audio = mp3_audio(3);
        assert_eq!(audio.len(), 12_000);
        assert!(
            audio
                .chunks(FRAME_LEN)
                .all(|frame| frame.starts_with(&MP3_FRAME_HEADER))
        );
        assert!(
            audio
                .chunks(FRAME_LEN)
                .all(|frame| !frame[4..].contains(&0xff))
        );
        assert_eq!(mp3_audio(0), Vec::<u8>::new());
    }
}
