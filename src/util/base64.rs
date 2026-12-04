//! Base64, alphabet standard (images des commentaires Vorbis, annonce AirPlay).

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodage avec remplissage `=`.
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = base64_encode_unpadded(bytes);
    while !out.len().is_multiple_of(4) {
        out.push('=');
    }
    out
}

/// Encodage sans remplissage (attendu par les appareils AirPlay).
pub(crate) fn base64_encode_unpadded(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, &byte)| acc | (u32::from(byte) << (16 - 8 * index)));
        for index in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(value >> (18 - 6 * index)) as usize & 63]));
        }
    }
    out
}

/// Décodage (remplissage facultatif, alphabet URL accepté, blancs ignorés).
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_with_and_without_padding() {
        for (bytes, padded) in [(&b""[..], ""), (b"f", "Zg=="), (b"fo", "Zm8="), (b"foo", "Zm9v"), (b"foob", "Zm9vYg==")] {
            assert_eq!(base64_encode(bytes), padded);
            assert_eq!(base64_encode_unpadded(bytes), padded.trim_end_matches('='));
            assert_eq!(base64_decode(padded).unwrap(), bytes);
            assert_eq!(base64_decode(padded.trim_end_matches('=')).unwrap(), bytes);
        }
        assert_eq!(base64_decode("Zm9v\nYg"), Some(b"foob".to_vec()));
        assert_eq!(base64_decode("Zm9v!"), None);
    }
}
