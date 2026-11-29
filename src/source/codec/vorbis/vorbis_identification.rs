use super::super::AudioCodec;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// Préfixe du paquet d'identification Ogg déjà reconnu par le conteneur.
pub(crate) fn identify_ogg_vorbis(packet: &[u8]) -> io::Result<AudioCodec> {
    if packet.len() < 30 {
        return Err(invalid("En-tête Vorbis tronqué"));
    }
    if packet[7..11] != [0; 4] {
        return Ok(AudioCodec::Unknown);
    }
    let small = packet[28] & 15;
    let large = packet[28] >> 4;
    if packet[11] == 0
        || packet[12..16] == [0; 4]
        || !(6..=13).contains(&small)
        || !(small..=13).contains(&large)
        || packet[29] & 1 == 0
    {
        return Err(invalid("Description Vorbis incohérente"));
    }
    return Ok(AudioCodec::Vorbis);
}
