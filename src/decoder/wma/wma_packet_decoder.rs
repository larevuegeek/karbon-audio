//! Choix du décodeur WMA d'après le format du flux audio (WAVEFORMATEX).

use super::wma_lossless_decoder::WmaLosslessDecoder;
use super::wma_pro_decoder::WmaProDecoder;
use super::wma_v2_decoder::WmaV2Decoder;
use super::wma_voice_decoder::WmaVoiceDecoder;
use crate::decoder::{AudioPlanes, PacketDecoder, unsupported};
use crate::source::format::asf::AsfAudioStream;
use std::io;

/// Variante WMA, d'après le champ `wFormatTag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WmaVariant {
    V1,
    V2,
    Pro,
    Lossless,
    Voice,
}

impl WmaVariant {
    pub(crate) fn from_tag(tag: u16) -> Option<Self> {
        match tag {
            0x0160 => Some(Self::V1),
            0x0161 => Some(Self::V2),
            0x0162 => Some(Self::Pro),
            0x0163 => Some(Self::Lossless),
            0x000A => Some(Self::Voice),
            _ => None,
        }
    }
}

/// Décodeur de paquets WMA : chaque paquet fait `block_align` octets ; un paquet vide signale
/// la fin du flux et rend les échantillons encore retenus. `reset` oublie l'état lié aux
/// paquets précédents (comme le `flush` de FFmpeg) ; l'état initial équivaut à un `reset`.
pub(crate) trait WmaPacketDecoder: PacketDecoder {
    /// Échantillons retirés au début du flux (retard du décodeur, comme FFmpeg).
    fn delay(&self) -> u64;
    /// Granularité des positions : échantillons d'une trame.
    fn frame_len(&self) -> u64;
    /// Plans du dernier bloc décodé.
    fn output(&self) -> AudioPlanes<'_>;
    /// Mode comptage, sur une instance dédiée recevant tous les paquets du flux dans l'ordre
    /// puis un paquet vide : échantillons que `decode` rendrait pour ce paquet en décodage
    /// continu depuis le début, en lisant le moins possible (aucune synthèse). `None` si la
    /// variante ne sait pas compter : un déplacement repart alors du début du flux.
    fn count_packet(&mut self, packet: &[u8]) -> Option<u64>;
    /// Échantillons que le premier paquet décodé après `reset` rend en général en moins qu'en
    /// décodage continu : marge initiale d'un déplacement.
    fn reset_loss(&self) -> u64;
    /// Échantillons faux en tête de sortie après `reset` (recouvrement absent) : décodés puis jetés.
    fn seek_preroll(&self) -> u64;
}

impl WmaPacketDecoder for WmaV2Decoder {
    fn delay(&self) -> u64 {
        2 * WmaV2Decoder::frame_len(self) as u64
    }

    fn frame_len(&self) -> u64 {
        WmaV2Decoder::frame_len(self) as u64
    }

    fn output(&self) -> AudioPlanes<'_> {
        self.planes()
    }

    fn count_packet(&mut self, packet: &[u8]) -> Option<u64> {
        Some(WmaV2Decoder::count_packet(self, packet) * WmaV2Decoder::frame_len(self) as u64)
    }

    fn reset_loss(&self) -> u64 {
        if self.uses_bit_reservoir() { WmaV2Decoder::frame_len(self) as u64 } else { 0 }
    }

    fn seek_preroll(&self) -> u64 {
        WmaV2Decoder::frame_len(self) as u64
    }
}

/// WMA Pro : la première trame après un `reset` n'est pas rendue (retirée en interne,
/// comme la référence) ; un paquet décodé après `reset` perd la trame commencée dans le
/// paquet précédent et cette première trame.
impl WmaPacketDecoder for WmaProDecoder {
    fn delay(&self) -> u64 {
        0
    }

    fn frame_len(&self) -> u64 {
        self.samples_per_frame() as u64
    }

    fn output(&self) -> AudioPlanes<'_> {
        self.planes()
    }

    fn count_packet(&mut self, packet: &[u8]) -> Option<u64> {
        Some(WmaProDecoder::count_packet(self, packet)? * self.samples_per_frame() as u64)
    }

    /// Cas courant : trame à cheval perdue, plus la première trame non rendue. Un paquet sans
    /// trame à cheval (champ « bits de la trame précédente » nul) ne perd que la seconde.
    fn reset_loss(&self) -> u64 {
        2 * self.samples_per_frame() as u64
    }

    fn seek_preroll(&self) -> u64 {
        0
    }
}

/// Sans perte : aucun retard (la référence ne retire rien) ; une trame n'est rendue qu'une
/// fois complétée par le paquet suivant, et après `reset` le décodage attend une tuile repère.
impl WmaPacketDecoder for WmaLosslessDecoder {
    fn delay(&self) -> u64 {
        0
    }

    fn frame_len(&self) -> u64 {
        self.samples_per_frame() as u64
    }

    fn output(&self) -> AudioPlanes<'_> {
        self.planes()
    }

    fn count_packet(&mut self, packet: &[u8]) -> Option<u64> {
        WmaLosslessDecoder::count_packet(self, packet)
    }

    fn reset_loss(&self) -> u64 {
        0
    }

    fn seek_preroll(&self) -> u64 {
        0
    }
}

/// WMA Voice : aucun retard ; après `reset`, la super-trame à cheval sur le paquet précédent
/// est perdue et les mémoires des filtres repartent de zéro.
impl WmaPacketDecoder for WmaVoiceDecoder {
    fn delay(&self) -> u64 {
        0
    }

    fn frame_len(&self) -> u64 {
        self.samples_per_frame() as u64
    }

    fn output(&self) -> AudioPlanes<'_> {
        self.planes()
    }

    /// Les super-trames n'annoncent pas leur longueur : compter demande de tout analyser.
    fn count_packet(&mut self, _packet: &[u8]) -> Option<u64> {
        None
    }

    fn reset_loss(&self) -> u64 {
        self.samples_per_frame() as u64
    }

    fn seek_preroll(&self) -> u64 {
        self.samples_per_frame() as u64
    }
}

pub(crate) fn make_wma_decoder(stream: &AsfAudioStream) -> io::Result<Box<dyn WmaPacketDecoder>> {
    match WmaVariant::from_tag(stream.format_tag) {
        Some(WmaVariant::V1 | WmaVariant::V2) => Ok(Box::new(WmaV2Decoder::new(stream)?)),
        Some(WmaVariant::Pro) => Ok(Box::new(WmaProDecoder::new(stream)?)),
        Some(WmaVariant::Lossless) => Ok(Box::new(WmaLosslessDecoder::new(stream)?)),
        Some(WmaVariant::Voice) => Ok(Box::new(WmaVoiceDecoder::new(stream)?)),
        None => Err(unsupported("Codec ASF non pris en charge")),
    }
}
