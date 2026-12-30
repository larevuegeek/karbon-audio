//! Choix du décodeur de paquets d'une piste Matroska, d'après sa configuration et, si le
//! conteneur n'en porte pas (AC-3, MP3, WavPack, TrueHD) ou pour l'AAC (SBR implicite), sa première
//! trame.

use crate::decoder::aac::AacDecoder;
use crate::decoder::ac3::{Ac3PacketDecoder, ac3_config_from_frame};
use crate::decoder::alac::AlacDecoder;
#[cfg(feature = "dts")]
use crate::decoder::dts::DtsPacketDecoder;
use crate::decoder::flac::FlacPacketDecoder;
use crate::decoder::mpeg_audio::{FrameHeader, MpegFrameDecoder};
use crate::decoder::opus::{OpusDecoder, OpusHeader};
use crate::decoder::pcm::PcmPacketDecoder;
use crate::decoder::truehd::{MAX_SYNC_INTERVAL, TrueHdPacketDecoder};
use crate::decoder::tta::{TtaPacketDecoder, samples_from_duration};
use crate::decoder::vorbis::VorbisDecoder;
use crate::decoder::wavpack::WavPackPacketDecoder;
use crate::decoder::{DecoderOptions, PacketDecoder, invalid_data, unsupported};
use crate::source::format::matroska::{MatroskaCodec, MatroskaReader};
use crate::source::format::tta::TtaStream;
use std::io;

/// Les `count` premiers paquets de la piste, au plus ; la lecture revient au début.
fn first_packets(reader: &mut MatroskaReader, count: usize) -> io::Result<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    while packets.len() < count {
        let Some(packet) = reader.next_packet()? else { break };
        packets.push(packet.data.to_vec());
    }
    reader.rewind()?;
    Ok(packets)
}

/// Décodeur de la piste et échantillons à décoder avant une position cherchée pour que le
/// décodeur converge (recouvrement MDCT, réservoir MP3, pré-roulage Opus de 80 ms).
pub(super) fn open_packet_decoder(
    reader: &mut MatroskaReader,
    options: DecoderOptions,
) -> io::Result<(Box<dyn PacketDecoder>, u64)> {
    let track = reader.track().clone();
    let needs_frame = matches!(
        track.codec,
        MatroskaCodec::Aac { .. } | MatroskaCodec::Ac3 { .. } | MatroskaCodec::MpegAudio | MatroskaCodec::WavPack { .. }
    );
    let mut first = Vec::new();
    if needs_frame {
        // L'AAC consulte jusqu'à huit trames pour détecter un SBR implicite.
        let mut aac = match &track.codec {
            MatroskaCodec::Aac { audio_specific_config } => Some(AacDecoder::new(audio_specific_config)?),
            _ => None,
        };
        for _ in 0..8 {
            let Some(packet) = reader.next_packet()? else { break };
            if first.is_empty() {
                first = packet.data.to_vec();
            }
            // Trame AAC indécodable : la suivante est consultée.
            let undecodable = aac.as_mut().is_some_and(|decoder| decoder.detect_implicit_sbr(packet.data).is_err());
            if !undecodable {
                break;
            }
        }
        reader.rewind()?;
        if let Some(decoder) = aac {
            let preroll = if decoder.sbr_active() { 3 * 1024 } else { 2 * 1024 };
            return Ok((Box::new(decoder), preroll));
        }
    }
    #[cfg(not(feature = "dts"))]
    if track.codec == MatroskaCodec::Dts {
        return Err(unsupported(crate::decoder::audio_decoder_factory::DTS_DISABLED));
    }
    #[cfg(feature = "dts")]
    if track.codec == MatroskaCodec::Dts {
        // Disposition d'après les premiers paquets (l'XLL peut n'apparaître qu'après le Core).
        let packets = first_packets(reader, 16)?;
        let decoder = DtsPacketDecoder::new(packets.iter().map(Vec::as_slice))?;
        // Bancs QMF et prédiction : 8192 échantillons, comme le décodeur de flux brut.
        return Ok((Box::new(decoder), 8192));
    }
    if track.codec == MatroskaCodec::TrueHd {
        // Disposition d'après la première synchronisation majeure, même si le flux a été coupé.
        let packets = first_packets(reader, 2 * MAX_SYNC_INTERVAL)?;
        let decoder = TrueHdPacketDecoder::new(packets.iter().map(Vec::as_slice))?;
        let interval = MAX_SYNC_INTERVAL as u64 * decoder.unit_frames();
        return Ok((Box::new(decoder), interval));
    }
    let rate = track.sample_rate;
    Ok(match &track.codec {
        MatroskaCodec::Opus { head } => (Box::new(OpusDecoder::new(&OpusHeader::parse_ogg(head)?)), 3840),
        MatroskaCodec::Vorbis { identification, setup } => {
            (Box::new(VorbisDecoder::new(identification, setup, options.gapless)?), 4096)
        }
        MatroskaCodec::Flac { stream_info } => (Box::new(FlacPacketDecoder::new(stream_info)?), 0),
        MatroskaCodec::Alac { cookie } => (Box::new(AlacDecoder::new(cookie)?), 0),
        MatroskaCodec::Ac3 { .. } => {
            let (eac3, config) = ac3_config_from_frame(&first).ok_or_else(|| invalid_data("Trame AC-3 initiale invalide"))?;
            (Box::new(Ac3PacketDecoder::new(eac3, &config, rate)?), 1536)
        }
        MatroskaCodec::MpegAudio => {
            let word = first.get(..4).map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()));
            let header = word.and_then(FrameHeader::parse).ok_or_else(|| invalid_data("Trame MPEG initiale invalide"))?;
            (Box::new(MpegFrameDecoder::new(&header)), 2 * 1152)
        }
        MatroskaCodec::Pcm { encoding } => (Box::new(PcmPacketDecoder::new(*encoding, rate, track.channels)?), 0),
        // Blocs indépendants : aucun pré-roulage.
        MatroskaCodec::WavPack { version } => (Box::new(WavPackPacketDecoder::new(*version, &first, rate)?), 0),
        MatroskaCodec::Tta { bits } => {
            let segment = reader.segment();
            let total_samples = segment.duration.map_or(0, |duration| samples_from_duration(duration, segment.timestamp_scale, rate));
            let stream = TtaStream { channels: track.channels, bits: *bits, sample_rate: rate, total_samples };
            (Box::new(TtaPacketDecoder::new(stream)?), 0)
        }
        MatroskaCodec::Aac { .. } | MatroskaCodec::Dts | MatroskaCodec::TrueHd => unreachable!("traité avec les premières trames"),
        MatroskaCodec::Other => return Err(unsupported("Codec Matroska non pris en charge")),
    })
}
