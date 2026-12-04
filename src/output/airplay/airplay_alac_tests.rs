use super::*;

/// Relit une trame (sert aussi au faux appareil des tests de session).
pub(crate) fn decode_stereo(frame: &[u8]) -> Vec<i16> {
    let mut position = 0usize;
    let mut get = |count: usize| {
        let mut value = 0u32;
        for _ in 0..count {
            let bit = (frame[position / 8] >> (7 - position % 8)) & 1;
            value = (value << 1) | u32::from(bit);
            position += 1;
        }
        value
    };
    assert_eq!(get(3), 1, "élément stéréo");
    assert_eq!(get(16), 0);
    assert_eq!(get(1), 1);
    assert_eq!(get(2), 0);
    assert_eq!(get(1), 1, "non compressé");
    let frames = get(32) as usize;
    let samples = (0..frames * 2).map(|_| get(16) as u16 as i16).collect();
    assert_eq!(get(3), 7, "fin de trame");
    samples
}

#[test]
fn writes_a_readable_uncompressed_frame() {
    let pcm: Vec<i16> = (0..FRAMES_PER_PACKET * 2).map(|index| (index as i16).wrapping_mul(97).wrapping_sub(12_000)).collect();
    let mut out = Vec::new();
    encode_stereo(&pcm, &mut out);
    assert_eq!(out.len(), (55 + 32 * FRAMES_PER_PACKET + 3).div_ceil(8));
    // Mêmes premiers octets que libraop.
    assert_eq!(&out[..3], &[0x20, 0x00, 0x12]);
    assert_eq!(decode_stereo(&out), pcm);
}
