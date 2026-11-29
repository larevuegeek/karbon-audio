use super::super::AudioCodec;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// Préfixe du paquet d'identification Ogg déjà reconnu par le conteneur.
pub(crate) fn identify_ogg_flac(packet: &[u8]) -> io::Result<AudioCodec> {
    if packet.len() < 51 {
        return Err(invalid("En-tête Ogg FLAC tronqué"));
    }
    if packet[5..7] != [1, 0] {
        return Ok(AudioCodec::Unknown);
    }
    if &packet[9..13] != b"fLaC" || packet[13] & 0x7F != 0 || packet[14..17] != [0, 0, 34] {
        return Err(invalid("Description Ogg FLAC incohérente"));
    }
    return Ok(AudioCodec::Flac);
}
