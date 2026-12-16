//! Apple Lossless frames in their uncompressed ("escape") form.
//!
//! A receiver decodes ALAC; the player has no encoder and does not need one: an ALAC frame may
//! carry its samples verbatim (the escape flag), which every decoder accepts. A frame is a
//! channel pair element: the 3-bit tag `001`, a 4-bit instance tag, 12 unused bits and a 4-bit
//! header of the partial-frame flag, the 2-bit shifted-bytes count and the escape flag (here
//! `0001`: a whole frame, nothing shifted, uncompressed); then every sample as 16 bits, most
//! significant bit first, left then right; then the end tag `111`, padded with zeros to a byte.
//! A whole frame holds the number of frames the SDP `fmtp` line names (352).

use super::FRAMES;

/// The bytes of 352 stereo frames of 16-bit PCM.
pub const PCM_BYTES: usize = FRAMES * 4;

/// The size of one verbatim frame: 23 header bits, 352 × 2 × 16 sample bits, 3 end bits, padded.
pub const FRAME_BYTES: usize = (23 + FRAMES * 32 + 3).div_ceil(8);

/// Pack into the caller's packet scratch space. The 23-bit header leaves
/// one bit in the third byte for the high bit of the first sample.
pub fn pack(pcm: &[u8], frame: &mut [u8; FRAME_BYTES]) {
    debug_assert_eq!(pcm.len(), PCM_BYTES);
    frame[..2].copy_from_slice(&[0x20, 0]);
    let mut carry = 0x02;
    for ([lo, hi], pair) in pcm
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .zip(frame[2..2 + PCM_BYTES].as_chunks_mut::<2>().0)
    {
        pair[0] = carry | (hi >> 7);
        pair[1] = (hi << 1) | (lo >> 7);
        carry = lo << 1;
    }
    // End tag 111 followed by six zero bits.
    frame[FRAME_BYTES - 2] = carry | 1;
    frame[FRAME_BYTES - 1] = 0xc0;
}

#[cfg(test)]
pub fn verbatim(pcm: &[u8]) -> Option<Vec<u8>> {
    if pcm.len() != PCM_BYTES {
        return None;
    }
    let mut frame = [0; FRAME_BYTES];
    pack(pcm, &mut frame);
    Some(frame.to_vec())
}

/// A decoder of exactly this frame shape, to check the round trip.
#[cfg(test)]
pub(crate) fn decode(frame: &[u8]) -> Option<Vec<u8>> {
    let bit = |index: usize| (frame.get(index / 8).copied().unwrap_or(0) >> (7 - index % 8)) & 1;
    let read = |from: usize, count: usize| {
        (from..from + count).fold(0u32, |acc, i| (acc << 1) | u32::from(bit(i)))
    };
    if read(0, 3) != 1 || read(19, 4) != 0b0001 {
        return None;
    }
    let mut pcm = Vec::new();
    for index in 0..FRAMES * 2 {
        let value = read(23 + index * 16, 16) as u16;
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    (read(23 + FRAMES * 32, 3) == 0b111).then_some(pcm)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference: the frame spelled out as a string of bits, then packed.
    fn reference(pcm: &[u8]) -> Vec<u8> {
        let mut text = String::from("001");
        text += "0000";
        text += "000000000000";
        text += "0001";
        for sample in pcm.as_chunks::<2>().0 {
            let value = i16::from_le_bytes(*sample);
            text += &format!("{:016b}", value as u16);
        }
        text += "111";
        while text.len() % 8 != 0 {
            text.push('0');
        }
        text.as_bytes()
            .chunks(8)
            .map(|byte| {
                byte.iter()
                    .fold(0u8, |acc, bit| (acc << 1) | u8::from(*bit == b'1'))
            })
            .collect()
    }

    fn ramp() -> Vec<u8> {
        (0..FRAMES * 2)
            .flat_map(|i| ((i as i32 * 187 - 30_000) as i16).to_le_bytes())
            .collect()
    }

    #[test]
    fn a_frame_is_bit_exact_against_the_reference() {
        let pcm = ramp();
        assert_eq!(verbatim(&pcm), Some(reference(&pcm)));
        let extremes: Vec<u8> = [i16::MIN, i16::MAX, 0, -1]
            .iter()
            .cycle()
            .take(FRAMES * 2)
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(verbatim(&extremes), Some(reference(&extremes)));
    }

    #[test]
    fn the_header_and_size_are_what_a_decoder_expects() {
        let frame = verbatim(&vec![0; PCM_BYTES]).unwrap_or_default();
        assert_eq!(frame.len(), FRAME_BYTES);
        assert_eq!(FRAME_BYTES, 1_412);
        // 001 0000 0 | 00000000 | 0000 0001 0 ... : the tag, the instance, the header word.
        assert_eq!(&frame[..3], &[0x20, 0x00, 0x02]);
    }

    #[test]
    fn a_frame_decodes_back_to_its_samples() {
        let pcm = ramp();
        let frame = verbatim(&pcm).unwrap_or_default();
        assert_eq!(decode(&frame), Some(pcm));
    }

    #[test]
    fn only_a_whole_frame_is_encoded() {
        assert_eq!(verbatim(&[0; 4]), None);
        assert_eq!(verbatim(&vec![0; PCM_BYTES + 4]), None);
    }
}
