use super::*;
use crate::source::codec::AudioCodec;

fn header(rate: u32, mode: u32, channels: u32, frames: u32) -> Vec<u8> {
    let mut packet = b"Speex   1.2.1".to_vec();
    packet.resize(28, 0);
    // Version, taille, fréquence, mode, version du flux, canaux, débit, trame, VBR, trames par
    // paquet, en-têtes supplémentaires, réservés.
    for value in [1, 80, rate, mode, 4, channels, u32::MAX, 160 << mode, 0, frames, 1, 0, 0] {
        packet.extend_from_slice(&value.to_le_bytes());
    }
    packet
}

#[test]
fn parses_the_fields() {
    let parsed = SpeexHeader::parse(&header(16_000, 1, 2, 3)).unwrap();
    assert_eq!(parsed, SpeexHeader { rate: 16_000, mode: 1, channels: 2, frames_per_packet: 3, extra_headers: 1 });
    assert_eq!(parsed.frame_size(), 320);
    assert_eq!(identify_ogg_speex(&header(8000, 0, 1, 1)).unwrap(), AudioCodec::Speex);
    // Fréquence absente : celle du mode ; zéro trame par paquet : une.
    let parsed = SpeexHeader::parse(&header(0, 2, 1, 0)).unwrap();
    assert_eq!((parsed.rate, parsed.frames_per_packet, parsed.frame_size()), (32_000, 1, 640));
}

#[test]
fn rejects_invalid_headers() {
    assert!(SpeexHeader::parse(&header(8000, 3, 1, 1)).is_err());
    assert!(SpeexHeader::parse(&header(8000, 0, 3, 1)).is_err());
    assert!(SpeexHeader::parse(&header(8000, 0, 1, 1)[..79]).is_err());
    let mut version = header(8000, 0, 1, 1);
    version[44] = 3;
    assert!(SpeexHeader::parse(&version).is_err());
}
