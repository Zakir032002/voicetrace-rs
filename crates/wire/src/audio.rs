mod mulaw;

pub use mulaw::encode_mulaw_audioop_312;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vt_core::Turn;

pub const SAMPLE_RATE: u32 = 8_000;
pub const CONTENT_TYPE: &str = "audio/x-mulaw";
const SAMPLES_PER_FRAME: usize = (SAMPLE_RATE / 50) as usize;

pub fn fixture(turn: Turn) -> String {
    // G.711 mu-law codewords near zero. Distinct and deterministic for the two replies.
    let sample = match turn {
        Turn::A => 0xfe,
        Turn::B => 0x7e,
    };
    STANDARD.encode([sample; SAMPLES_PER_FRAME])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixtures_are_distinct_padded_twenty_millisecond_frames() {
        let a = fixture(Turn::A);
        let b = fixture(Turn::B);
        assert_eq!(a.len(), 216);
        assert_eq!(b.len(), 216);
        assert!(a.ends_with("==") && b.ends_with("=="));
        assert_eq!(STANDARD.decode(a).unwrap(), [0xfe; 160]);
        assert_eq!(STANDARD.decode(b).unwrap(), [0x7e; 160]);
    }
}
