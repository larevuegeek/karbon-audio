use super::super::AudioCodec;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// Préfixe du paquet d'identification Ogg déjà reconnu par le conteneur.
pub(crate) fn identify_ogg_opus(
    packet: &[u8],
    complete_length: usize,
) -> io::Result<AudioCodec> {
    if packet.len() < 19 {
        return Err(invalid("En-tête Opus tronqué"));
    }
    if packet[8] > 15 {
        return Ok(AudioCodec::Unknown);
    }
    let channels = usize::from(packet[9]);
    if channels == 0
        || (packet[18] == 0 && channels > 2)
        || (packet[18] != 0 && complete_length < 21 + channels)
    {
        return Err(invalid("Description Opus incohérente"));
    }
    return Ok(AudioCodec::Opus);
}
