//! Codecs transportés dans Ogg : décodage d'un paquet, et durée d'un paquet sans le décoder
//! (nécessaire pour dater les paquets d'une page à partir de sa position granulaire).

use crate::decoder::flac::{FlacFrameDecoder, parse_frame_header};
use crate::decoder::opus::{OpusDecoder, OpusHeader, opus_packet_duration};
use crate::decoder::speex::SpeexDecoder;
use crate::decoder::vorbis::VorbisDecoder;
use crate::decoder::{AudioBlock, AudioSpec, PacketDecoder};
use crate::source::codec::flac::FlacStreamInfo;
use crate::source::codec::speex::SpeexHeader;
use std::io;

pub(crate) trait OggPacketCodec: PacketDecoder {
    /// Les positions granulaires rognent la sortie (Vorbis) ; Symphonia rend toutes les
    /// trames Ogg FLAC sans rognage.
    const TRIMS: bool;
    /// Un paquet doit être décodé avant la position cherchée (recouvrement Vorbis).
    const PRE_ROLL: bool;
    /// Échantillons à décoder avant la position cherchée pour que le décodeur converge.
    const PRE_ROLL_FRAMES: u64 = 0;
    /// Un trou dans les positions granulaires (page perdue ou au CRC faux) est comblé par
    /// `PacketDecoder::conceal`, avec la redondance du paquet suivant.
    const CONCEALS_GAPS: bool = false;
    /// Les positions granulaires retardent le flux du délai de l'encodeur (Speex) : les
    /// échantillons datés avant zéro sont écartés, même dans un flux d'une seule page.
    const GRANULE_DELAY: bool = false;

    /// Échantillons décodés à écarter au début du flux, au-delà du premier paquet s'il le faut.
    fn initial_skip(&self) -> u64 {
        0
    }

    /// Paquet de données audio ; les autres (en-têtes) sont ignorés.
    fn is_audio(packet: &[u8]) -> bool;

    /// Durée rendue par le paquet et échantillons d'amorçage à retirer en tête.
    fn packet_duration(&mut self, packet: &[u8]) -> (u64, u64);

    /// Oublie le paquet précédent de l'analyse des durées.
    fn reset_durations(&mut self);

    /// Retire `skip` échantillons en tête du dernier bloc décodé (`frames` échantillons).
    fn discard_front(&mut self, skip: usize, frames: usize);

    fn block(&self, frames: usize) -> AudioBlock<'_>;
}

pub(crate) struct OggVorbisCodec {
    decoder: VorbisDecoder,
    /// Taille du paquet précédent pour l'analyse des durées (indépendante du décodage).
    previous_long: Option<bool>,
}

impl OggVorbisCodec {
    pub(crate) fn new(decoder: VorbisDecoder) -> Self {
        Self {
            decoder,
            previous_long: None,
        }
    }
}

impl PacketDecoder for OggVorbisCodec {
    fn spec(&self) -> AudioSpec {
        self.decoder.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        self.decoder.decode(packet)
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

impl OggPacketCodec for OggVorbisCodec {
    const TRIMS: bool = true;
    const PRE_ROLL: bool = true;

    fn is_audio(packet: &[u8]) -> bool {
        packet.first().is_some_and(|&kind| kind & 1 == 0)
    }

    fn packet_duration(&mut self, packet: &[u8]) -> (u64, u64) {
        let Some(long) = self.decoder.packet_block(packet) else {
            return (0, 0);
        };
        let current = self.decoder.block_size(long) as u64;
        match self.previous_long.replace(long) {
            Some(previous) => ((self.decoder.block_size(previous) as u64 + current) / 4, 0),
            // Premier paquet : il amorce le recouvrement, sa moitié est retirée.
            None => (current / 2, current / 2),
        }
    }

    fn reset_durations(&mut self) {
        self.previous_long = None;
    }

    fn discard_front(&mut self, skip: usize, frames: usize) {
        self.decoder.discard_front(skip, frames);
    }

    fn block(&self, frames: usize) -> AudioBlock<'_> {
        self.decoder.block(frames)
    }
}

pub(crate) struct OggFlacCodec {
    frame: FlacFrameDecoder,
}

impl OggFlacCodec {
    pub(crate) fn new(info: &FlacStreamInfo) -> Self {
        Self {
            frame: FlacFrameDecoder::new(info),
        }
    }
}

impl PacketDecoder for OggFlacCodec {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let decoded = self.frame.decode(packet)?;
        Ok(self.frame.block(decoded.header.block_size as usize))
    }

    fn reset(&mut self) {}
}

impl OggPacketCodec for OggFlacCodec {
    const TRIMS: bool = false;
    const PRE_ROLL: bool = false;

    fn is_audio(packet: &[u8]) -> bool {
        packet.first() == Some(&0xFF)
    }

    fn packet_duration(&mut self, packet: &[u8]) -> (u64, u64) {
        let duration = parse_frame_header(packet).map_or(0, |header| u64::from(header.block_size));
        (duration, 0)
    }

    fn reset_durations(&mut self) {}

    fn discard_front(&mut self, skip: usize, frames: usize) {
        self.frame.discard_front(skip, frames);
    }

    fn block(&self, frames: usize) -> AudioBlock<'_> {
        self.frame.block(frames)
    }
}

/// Opus (RFC 7845) : pré-saut en tête, positions granulaires à 48 kHz, pré-roulage de 80 ms.
pub(crate) struct OggOpusCodec {
    decoder: OpusDecoder,
    pre_skip: u64,
}

impl OggOpusCodec {
    pub(crate) fn new(header: &OpusHeader) -> Self {
        Self {
            decoder: OpusDecoder::new(header),
            pre_skip: u64::from(header.pre_skip),
        }
    }
}

impl PacketDecoder for OggOpusCodec {
    fn spec(&self) -> AudioSpec {
        self.decoder.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = self.decoder.decode(packet);
        Ok(self.decoder.block(frames))
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }

    fn conceal(&mut self, frames: usize, next: Option<&[u8]>) -> Option<AudioBlock<'_>> {
        PacketDecoder::conceal(&mut self.decoder, frames, next)
    }
}

impl OggPacketCodec for OggOpusCodec {
    const TRIMS: bool = true;
    const PRE_ROLL: bool = true;
    const PRE_ROLL_FRAMES: u64 = 3840;
    const CONCEALS_GAPS: bool = true;

    fn initial_skip(&self) -> u64 {
        self.pre_skip
    }

    fn is_audio(packet: &[u8]) -> bool {
        !packet.is_empty() && !packet.starts_with(b"OpusHead") && !packet.starts_with(b"OpusTags")
    }

    fn packet_duration(&mut self, packet: &[u8]) -> (u64, u64) {
        (opus_packet_duration(packet) as u64, 0)
    }

    fn reset_durations(&mut self) {}

    fn discard_front(&mut self, skip: usize, frames: usize) {
        self.decoder.discard_front(skip, frames);
    }

    fn block(&self, frames: usize) -> AudioBlock<'_> {
        self.decoder.block(frames)
    }
}

/// Speex : `frames_per_packet` trames par paquet ; positions granulaires diminuées du délai
/// de l'encodeur.
pub(crate) struct OggSpeexCodec {
    decoder: SpeexDecoder,
}

impl OggSpeexCodec {
    pub(crate) fn new(header: &SpeexHeader) -> Self {
        Self { decoder: SpeexDecoder::new(header) }
    }
}

impl PacketDecoder for OggSpeexCodec {
    fn spec(&self) -> AudioSpec {
        self.decoder.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = self.decoder.decode(packet)?;
        Ok(self.decoder.block(frames))
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }
}

impl OggPacketCodec for OggSpeexCodec {
    const TRIMS: bool = true;
    const PRE_ROLL: bool = true;
    /// Mémoires des filtres de synthèse et historique de l'excitation : la prédiction à long
    /// terme propage longtemps l'écart d'un départ à froid (6 s en bande étroite, 1,5 s en
    /// ultra-large, quelques millisecondes de calcul).
    const PRE_ROLL_FRAMES: u64 = 48_000;
    const GRANULE_DELAY: bool = true;

    /// Délai propre du décodeur (40 échantillons par bande), absent des positions
    /// granulaires : retiré en plus, comme le fait speexdec.
    fn initial_skip(&self) -> u64 {
        self.decoder.lookahead()
    }

    /// Les en-têtes (commentaires, en-têtes supplémentaires) précèdent la première page lue.
    fn is_audio(packet: &[u8]) -> bool {
        !packet.is_empty()
    }

    fn packet_duration(&mut self, _packet: &[u8]) -> (u64, u64) {
        (self.decoder.packet_duration(), 0)
    }

    fn reset_durations(&mut self) {}

    fn discard_front(&mut self, skip: usize, frames: usize) {
        self.decoder.discard_front(skip, frames);
    }

    fn block(&self, frames: usize) -> AudioBlock<'_> {
        self.decoder.block(frames)
    }
}
