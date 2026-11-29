//! Point unique de choix du décodeur de paquets d'une piste MPEG-4.

use crate::decoder::aac::AacDecoder;
use crate::decoder::ac3::Ac3PacketDecoder;
use crate::decoder::alac::AlacDecoder;
use crate::decoder::amr::AmrPacketDecoder;
use crate::decoder::flac::FlacPacketDecoder;
use crate::decoder::mpeg_audio::{FrameHeader, MpegFrameDecoder};
use crate::decoder::opus::{OpusDecoder, OpusHeader};
use crate::decoder::{PacketDecoder, invalid_data, unsupported};
use crate::source::format::mpeg4::{Mpeg4Codec, Mpeg4Reader, Mpeg4Track};
use std::io;

/// Décodeur du codec de la piste.
pub(crate) fn make_packet_decoder(
    track: &Mpeg4Track,
) -> io::Result<Box<dyn PacketDecoder>> {
    match &track.codec {
        Mpeg4Codec::Alac { cookie } => Ok(Box::new(AlacDecoder::new(cookie)?)),
        Mpeg4Codec::Aac { audio_specific_config } => Ok(Box::new(AacDecoder::new(audio_specific_config)?)),
        Mpeg4Codec::Flac { stream_info } => Ok(Box::new(FlacPacketDecoder::new(stream_info)?)),
        Mpeg4Codec::Ac3 { eac3, config } => {
            Ok(Box::new(Ac3PacketDecoder::new(*eac3, config, track.sample_rate)?))
        }
        Mpeg4Codec::Opus { dops } => Ok(Box::new(OpusDecoder::new(&OpusHeader::parse_dops(dops)?))),
        Mpeg4Codec::MpegAudio { first_header } => {
            let header = FrameHeader::parse(u32::from_be_bytes(*first_header))
                .ok_or_else(|| invalid_data("En-tête MPEG Audio invalide"))?;
            Ok(Box::new(MpegFrameDecoder::new(&header)))
        }
        Mpeg4Codec::Amr { wide } => Ok(Box::new(AmrPacketDecoder::new(*wide))),
        Mpeg4Codec::Other(_) => Err(unsupported("Codec MPEG-4 non pris en charge")),
    }
}

/// Échantillons d'amorçage à retirer en tête quand le conteneur ne donne ni liste d'éditions
/// ni iTunSMPB : pré-saut annoncé par la box `dOps` d'Opus.
pub(super) fn default_skip(track: &Mpeg4Track) -> u64 {
    match &track.codec {
        Mpeg4Codec::Opus { dops } if dops.len() >= 4 => u64::from(u16::from_be_bytes([dops[2], dops[3]])),
        _ => 0,
    }
}

/// Paquets à décoder sans les rendre avant la position visée, pour reconstituer l'état
/// du décodeur (recouvrement des fenêtres MDCT de l'AAC et de l'AC-3). ALAC, FLAC :
/// paquets indépendants. MP3 : réservoir et recouvrement. Opus : 80 ms recommandés (4 paquets de 20 ms, la durée la plus courante).
pub(super) fn preroll_packets(track: &Mpeg4Track) -> u32 {
    match track.codec {
        Mpeg4Codec::Aac { .. } => 2,
        Mpeg4Codec::Ac3 { .. } => 1,
        Mpeg4Codec::Opus { .. } => 4,
        // Réservoir de bits du MP3 (jusqu'à 511 octets en arrière) et recouvrement MDCT.
        Mpeg4Codec::MpegAudio { .. } => 2,
        // Prédicteurs et historiques du décodeur AMR : 2 s d'amorce (une trame par paquet).
        Mpeg4Codec::Amr { .. } => 100,
        _ => 0,
    }
}

/// Décodeur de la piste du lecteur et paquets d'amorce ; avec SBR, une trame de plus (bancs
/// QMF et enveloppes codées par rapport à la trame précédente). L'AAC consulte le premier
/// paquet (SBR implicite), puis le lecteur revient à sa position.
pub(super) fn open_packet_decoder(reader: &mut Mpeg4Reader) -> io::Result<(Box<dyn PacketDecoder>, u32)> {
    let preroll = preroll_packets(reader.track());
    let Mpeg4Codec::Aac { audio_specific_config } = &reader.track().codec else {
        return Ok((make_packet_decoder(reader.track())?, preroll));
    };
    let mut decoder = AacDecoder::new(&audio_specific_config.clone())?;
    let position = reader.position();
    // Premier paquet décodable, parmi les huit premiers.
    for _ in 0..8 {
        let Ok(Some(packet)) = reader.next_packet() else { break };
        if decoder.detect_implicit_sbr(packet.data).is_ok() {
            break;
        }
    }
    reader.seek_to_packet(position);
    let preroll = preroll + u32::from(decoder.sbr_active());
    Ok((Box::new(decoder), preroll))
}
