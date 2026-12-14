//! Integer G.711 µ-law with the CPython 3.12 audioop rounding profile.

/// Convert signed PCM16 using the arithmetic shift and bias of CPython 3.12
/// `audioop.lin2ulaw(pcm, 2)`. This profile shifts before taking magnitude,
/// which also defines rounding for negative inputs near a quantization edge.
pub fn encode_mulaw_audioop_312(sample: i16) -> u8 {
    let quantized = i32::from(sample) >> 2;
    let biased = (quantized.unsigned_abs() + 33).min(8_191);
    let segment = biased.ilog2() - 5;
    let mantissa = (biased >> (segment + 1)) & 0x0f;
    let code = ((segment << 4) | mantissa) as u8;
    let mask = if quantized < 0 { 0x7f } else { 0xff };
    mask ^ code
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::encode_mulaw_audioop_312 as encode;

    #[test]
    fn zero_sign_segments_and_saturation() {
        for (pcm, code) in [
            (i16::MIN, 0x00),
            (-32_635, 0x00),
            (-32_623, 0x00),
            (-32_620, 0x00),
            (-512, 0x5b),
            (-121, 0x6f),
            (-120, 0x70),
            (-1, 0x7e),
            (0, 0xff),
            (3, 0xff),
            (4, 0xfe),
            (123, 0xf0),
            (124, 0xef),
            (512, 0xdb),
            (32_635, 0x80),
            (i16::MAX, 0x80),
        ] {
            assert_eq!(encode(pcm), code, "PCM {pcm}");
        }
    }

    fn decoded_magnitude(code: u8) -> u32 {
        let bits = u32::from(!code);
        let mantissa = bits & 0x0f;
        let segment = (bits >> 4) & 7;
        (((mantissa << 3) + 132) << segment) - 132
    }

    #[test]
    fn decoded_magnitude_is_monotone_on_both_signs() {
        let positive = (0..=i16::MAX).map(|s| decoded_magnitude(encode(s)));
        let negative = (i16::MIN..=-1).rev().map(|s| decoded_magnitude(encode(s)));
        for (first, second) in positive.clone().zip(positive.skip(1)) {
            assert!(first <= second);
        }
        for (first, second) in negative.clone().zip(negative.skip(1)) {
            assert!(first <= second);
        }
    }

    #[test]
    fn all_pcm16_codewords_match_the_pinned_profile_digest() {
        let mut hash = Sha256::new();
        for sample in i16::MIN..=i16::MAX {
            hash.update([encode(sample)]);
        }
        assert_eq!(
            format!("{:x}", hash.finalize()),
            "81d633c9e6972a18c74a58720b96cb8ca0bdd096d4060b646dd708c3b846019a"
        );
    }
}
