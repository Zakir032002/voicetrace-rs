use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use crate::audio::{CONTENT_TYPE, SAMPLE_RATE};

use super::MAX_AUDIO_BYTES;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Media {
    pub content_type: String,
    pub sample_rate: u32,
    pub payload: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PayloadProblem {
    UnsupportedFormat,
    InvalidBase64,
    EmptyPayload,
    OversizedPayload,
}

impl Media {
    pub(super) fn decode(self) -> Result<Vec<u8>, PayloadProblem> {
        if self.content_type != CONTENT_TYPE || self.sample_rate != SAMPLE_RATE {
            return Err(PayloadProblem::UnsupportedFormat);
        }
        if self.payload.len() > MAX_AUDIO_BYTES.div_ceil(3) * 4 {
            return Err(PayloadProblem::OversizedPayload);
        }
        let bytes = STANDARD
            .decode(self.payload)
            .map_err(|_| PayloadProblem::InvalidBase64)?;
        if bytes.len() > MAX_AUDIO_BYTES {
            return Err(PayloadProblem::OversizedPayload);
        }
        if bytes.is_empty() {
            return Err(PayloadProblem::EmptyPayload);
        }
        Ok(bytes)
    }
}

/// Metadata-only diagnostics for parsed playAudio messages. These observations
/// do not feed the protocol or ordering auditor.
#[derive(Default, Serialize)]
pub struct AudioDiagnostics {
    play_audio_frames: u64,
    unsupported_format: u64,
    invalid_base64: u64,
    empty_payload: u64,
    oversized_payload: u64,
    wave_container_candidates: u64,
    raw_duration: Durations,
}

#[derive(Default, Serialize)]
struct Durations {
    frames: u64,
    shorter_than_20_ms: u64,
    within_20_to_60_ms: u64,
    longer_than_60_ms: u64,
    min_us: Option<u64>,
    max_us: Option<u64>,
}

impl Durations {
    fn observe(&mut self, duration: u64) {
        self.frames += 1;
        self.min_us = Some(self.min_us.map_or(duration, |old| old.min(duration)));
        self.max_us = Some(self.max_us.map_or(duration, |old| old.max(duration)));
        match duration {
            0..20_000 => self.shorter_than_20_ms += 1,
            20_000..=60_000 => self.within_20_to_60_ms += 1,
            _ => self.longer_than_60_ms += 1,
        }
    }
}

impl AudioDiagnostics {
    pub(super) fn observe(&mut self, bytes: Result<&[u8], &PayloadProblem>) {
        self.play_audio_frames += 1;
        match bytes {
            Ok(bytes) if complete_wave(bytes).is_some() => self.wave_container_candidates += 1,
            Ok(bytes) => {
                // The supported declaration encodes one sample per byte.
                self.raw_duration
                    .observe(bytes.len() as u64 * 1_000_000 / u64::from(SAMPLE_RATE));
            }
            Err(PayloadProblem::UnsupportedFormat) => self.unsupported_format += 1,
            Err(PayloadProblem::InvalidBase64) => self.invalid_base64 += 1,
            Err(PayloadProblem::EmptyPayload) => self.empty_payload += 1,
            Err(PayloadProblem::OversizedPayload) => self.oversized_payload += 1,
        }
    }
}

// Recognize a complete, structurally plausible RIFF/WAVE in this payload.
// Do not accumulate or concatenate payloads to guess at a split container.
fn complete_wave(bytes: &[u8]) -> Option<()> {
    let (header, mut chunks) = bytes.split_at_checked(12)?;
    let declared = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || declared != bytes.len() - 8 {
        return None;
    }

    let mut alignment = None;
    let mut has_data = false;
    while !chunks.is_empty() {
        let (header, contents) = chunks.split_at_checked(8)?;
        let size = u32::from_le_bytes(header[4..].try_into().ok()?) as usize;
        let (chunk, tail) = contents.split_at_checked(size)?;
        chunks = tail.get(size % 2..)?;
        match &header[..4] {
            b"fmt " if alignment.is_none() => alignment = Some(wave_alignment(chunk)?),
            b"data" if !has_data && size.is_multiple_of(alignment?) => has_data = true,
            b"fmt " | b"data" => return None,
            _ => {}
        }
    }
    has_data.then_some(())
}

fn wave_alignment(format: &[u8]) -> Option<usize> {
    let fields = format.first_chunk::<16>()?;
    let tag = u16::from_le_bytes(fields[..2].try_into().ok()?);
    let channels = u16::from_le_bytes(fields[2..4].try_into().ok()?);
    let sample_rate = u32::from_le_bytes(fields[4..8].try_into().ok()?);
    let byte_rate = u32::from_le_bytes(fields[8..12].try_into().ok()?);
    let align = u16::from_le_bytes(fields[12..14].try_into().ok()?);
    let bits = u16::from_le_bytes(fields[14..].try_into().ok()?);
    if tag == 0 || channels == 0 || sample_rate == 0 || byte_rate == 0 || align == 0 {
        return None;
    }
    // PCM, IEEE float, A-law and µ-law store fixed-size channel samples.
    if matches!(tag, 1 | 3 | 6 | 7)
        && (u32::from(bits.div_ceil(8)) * u32::from(channels) != u32::from(align)
            || sample_rate.checked_mul(u32::from(align)) != Some(byte_rate))
    {
        return None;
    }
    Some(usize::from(align))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(payload: String) -> Media {
        Media {
            content_type: CONTENT_TYPE.into(),
            sample_rate: SAMPLE_RATE,
            payload,
        }
    }

    #[test]
    fn enforces_both_encoded_and_decoded_limits_and_distinguishes_errors() {
        let limit = media(STANDARD.encode([0xff; MAX_AUDIO_BYTES]));
        assert_eq!(limit.decode().unwrap().len(), MAX_AUDIO_BYTES);
        // One byte over the ceiling may still occupy the same Base64 length.
        for length in [MAX_AUDIO_BYTES + 1, MAX_AUDIO_BYTES + 4] {
            assert_eq!(
                media(STANDARD.encode(vec![0; length])).decode(),
                Err(PayloadProblem::OversizedPayload)
            );
        }
        assert_eq!(
            media(String::new()).decode(),
            Err(PayloadProblem::EmptyPayload)
        );
        for bad in ["!!!!", "cA", "cA=", "cA==\n", "cA====", "cB=="] {
            assert_eq!(
                media(bad.to_owned()).decode(),
                Err(PayloadProblem::InvalidBase64),
                "{bad}"
            );
        }
        let unsupported = Media {
            sample_rate: 16_000,
            ..media("cA==".into())
        };
        assert_eq!(unsupported.decode(), Err(PayloadProblem::UnsupportedFormat));
    }

    #[test]
    fn recognizes_complete_chunks_and_rejects_split_or_inconsistent_headers() {
        // Mono PCM8 with an odd-size JUNK chunk and one sample in the data chunk.
        let wave = b"RIFF0\0\0\0WAVEJUNK\x01\0\0\0x\0fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x01\0\0\0\xff\0";
        assert!(complete_wave(wave).is_some());
        for i in 0..wave.len() {
            assert!(complete_wave(&wave[..i]).is_none());
            assert!(complete_wave(&wave[i + 1..]).is_none());
        }
        let mut malformed = *wave;
        malformed[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(complete_wave(&malformed).is_none());
        let mut inconsistent = *wave;
        inconsistent[42] = 2; // block alignment disagrees with the PCM format.
        assert!(complete_wave(&inconsistent).is_none());
        let mut missing_pad = wave[..wave.len() - 1].to_vec();
        let size = (missing_pad.len() - 8) as u32;
        missing_pad[4..8].copy_from_slice(&size.to_le_bytes());
        assert!(complete_wave(&missing_pad).is_none());
        assert!(complete_wave(b"RIFF").is_none());
    }

    #[test]
    fn advises_with_inclusive_duration_boundaries_and_no_synthetic_timing() {
        let mut summary = AudioDiagnostics::default();
        for size in [1, 159, 160, 480, 481] {
            summary.observe(Ok(&vec![0xff; size]));
        }
        assert_eq!(summary.raw_duration.shorter_than_20_ms, 2);
        assert_eq!(summary.raw_duration.within_20_to_60_ms, 2);
        assert_eq!(summary.raw_duration.longer_than_60_ms, 1);
        assert_eq!(summary.raw_duration.min_us, Some(125));
        assert_eq!(summary.raw_duration.max_us, Some(60_125));
    }
}
