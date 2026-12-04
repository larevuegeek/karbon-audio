//! Décodage d'un fichier Ogg : choix du flux, en-têtes, datation des paquets par les
//! positions granulaires, rognage du début et de la fin, déplacement exact.
//!
//! Datation reproduite de Symphonia : une page commence où la précédente s'est terminée
//! (sa position granulaire) ; la première page se date à rebours depuis sa propre position.
//! Un paquet dont la fin dépasse la position de sa page est rogné d'autant (fin de flux).
//!
//! Pertes (Opus) : quand la position d'une page dépasse la fin de la précédente de plus que
//! la durée de ses paquets (page manquante, au CRC faux, ou paquets retirés), l'écart est
//! comblé par masquage, sa fin reconstruite par la FEC du premier paquet de la page.
//!
//! Déplacement : dichotomie sur les positions granulaires jusqu'à la dernière page qui se
//! termine avant la cible et contient un paquet complet ; ce paquet est décodé sans être
//! rendu (recouvrement Vorbis), puis les échantillons antérieurs à la cible sont écartés.
//! Le résultat est identique, au bit près, au décodage linéaire.

use super::ogg_packet_codec::{OggFlacCodec, OggOpusCodec, OggPacketCodec, OggSpeexCodec, OggVorbisCodec};
use crate::decoder::opus::OpusHeader;
use crate::decoder::vorbis::{VorbisDecoder, is_vorbis_identification};
use crate::decoder::{
    AudioBlock, AudioDecoder, AudioSpec, DecoderOptions, ReadSeek, invalid_data, unsupported,
};
use crate::source::codec::flac::{STREAM_INFO_LEN, parse_flac_stream_info};
use crate::source::codec::speex::SpeexHeader;
use crate::source::format::ogg::{
    OGG_NO_GRANULE, OGG_PROBE_CHUNK, OGG_STREAM_CHUNK, OggBosPage, OggPacketReader, OggPage, OggReader,
    OggStreamEvent, completed_packets, read_ogg_last_granule, read_ogg_stream_start,
};
use std::io;

/// La dichotomie s'arrête sous cet écart ; le reste est parcouru page par page.
/// Réduit en test pour exercer la dichotomie sur de petits fichiers.
const BISECTION_STOP: u64 = if cfg!(test) { 2 << 10 } else { 64 << 10 };

/// Plus long trou comblé (60 s à 48 kHz) ; au-delà, la position est tenue pour aberrante
/// et la page est datée comme sans perte.
const MAX_CONCEALED_GAP: u64 = 60 * 48_000;
/// Durée masquée par bloc rendu : un paquet Opus de 120 ms.
const CONCEALED_CHUNK: u64 = 5760;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OggCodecKind {
    Vorbis,
    Flac,
    Opus,
    Speex,
}

/// Codec du premier paquet d'un flux, avec les règles de détection de Symphonia.
fn codec_kind(packet: &[u8]) -> Option<OggCodecKind> {
    if packet.len() == 51
        && packet.starts_with(b"\x7FFLAC\x01")
        && &packet[9..13] == b"fLaC"
        && packet[13] & 0x7F == 0
        && packet[14..17] == [0, 0, STREAM_INFO_LEN as u8]
    {
        return Some(OggCodecKind::Flac);
    }
    if packet.len() == 30 && is_vorbis_identification(packet) {
        return Some(OggCodecKind::Vorbis);
    }
    if packet.starts_with(b"OpusHead") {
        return Some(OggCodecKind::Opus);
    }
    if packet.starts_with(b"Speex   ") {
        return Some(OggCodecKind::Speex);
    }
    None
}

#[derive(Debug, Clone, Copy)]
struct StreamOrigin {
    serial: u32,
    /// Première page qui n'est pas une page BOS : reprise du décodage depuis le début.
    data_offset: u64,
    bos_sequence: u32,
    last_granule: Option<u64>,
}

/// Ouvre le premier flux audio reconnu (numéro de série croissant, comme Symphonia).
pub(crate) fn open_ogg_decoder(
    source: Box<dyn ReadSeek>,
    options: DecoderOptions,
) -> io::Result<Box<dyn AudioDecoder>> {
    open_ogg_pages(OggReader::new(source)?, options)
}

/// Flux Ogg (radio, fichier en téléchargement) : la dernière page n'est pas cherchée, la
/// durée reste inconnue.
pub(crate) fn open_ogg_stream_decoder(
    source: Box<dyn ReadSeek>,
    options: DecoderOptions,
) -> io::Result<Box<dyn AudioDecoder>> {
    open_ogg_pages(OggReader::with_stream(source, true)?, options)
}

fn open_ogg_pages(mut pages: OggReader, options: DecoderOptions) -> io::Result<Box<dyn AudioDecoder>> {
    let start = read_ogg_stream_start(&mut pages)?;
    let mut streams: Vec<&OggBosPage> = start.streams.iter().collect();
    streams.sort_by_key(|stream| stream.serial);
    let Some((stream, kind)) = streams
        .into_iter()
        .find_map(|stream| codec_kind(stream.packet.as_deref()?).map(|kind| (stream, kind)))
    else {
        return Err(unsupported("Aucun flux audio Ogg pris en charge"));
    };
    let identification = stream.packet.clone().unwrap_or_default();
    let opus = if kind == OggCodecKind::Opus { Some(OpusHeader::parse_ogg(&identification)?) } else { None };
    let last_granule = if pages.is_stream() {
        None
    } else {
        pages.set_chunk(OGG_PROBE_CHUNK);
        let last = read_ogg_last_granule(&mut pages, stream.serial, start.data_offset)?;
        pages.set_chunk(OGG_STREAM_CHUNK);
        last
    };
    let mut origin = StreamOrigin {
        serial: stream.serial,
        data_offset: start.data_offset,
        bos_sequence: stream.sequence,
        last_granule,
    };
    let mut reader = OggPacketReader::new(pages, origin.serial);
    reader.reposition(origin.data_offset, Some(origin.bos_sequence))?;
    if let Some(header) = opus {
        let OggStreamEvent::Page(page) = reader.next_page()? else {
            return Err(invalid_data("Flux Ogg Opus sans données"));
        };
        let codec = OggOpusCodec::new(&header);
        return Ok(Box::new(OggDecoder::new(reader, codec, origin, page, options)?));
    }
    if kind == OggCodecKind::Speex {
        let header = SpeexHeader::parse(&identification)?;
        // Commentaires et en-têtes supplémentaires : le flux reprend à la page qui suit.
        let mut headers = 1 + header.extra_headers as usize;
        let page = loop {
            let OggStreamEvent::Page(page) = reader.next_page()? else {
                return Err(invalid_data("Flux Ogg Speex sans données"));
            };
            if headers == 0 {
                break page;
            }
            headers = headers.saturating_sub(reader.packet_count());
        };
        origin.data_offset = page.offset;
        origin.bos_sequence = page.header.sequence.wrapping_sub(1);
        let codec = OggSpeexCodec::new(&header);
        return Ok(Box::new(OggDecoder::new(reader, codec, origin, page, options)?));
    }
    if kind == OggCodecKind::Flac {
        let info = parse_flac_stream_info(&identification[17..])?;
        let OggStreamEvent::Page(page) = reader.next_page()? else {
            return Err(invalid_data("Flux Ogg FLAC sans données"));
        };
        let mut decoder = OggDecoder::new(reader, OggFlacCodec::new(&info), origin, page, options)?;
        if decoder.total.is_none() && info.total_samples != 0 {
            decoder.total = Some(info.total_samples);
        }
        return Ok(Box::new(decoder));
    }
    // Vorbis : le paquet de configuration (type 5) précède les paquets audio.
    loop {
        let OggStreamEvent::Page(page) = reader.next_page()? else {
            return Err(invalid_data("En-tête de configuration Vorbis absent"));
        };
        let mut setup = None;
        for index in 0..reader.packet_count() {
            let packet = reader.packet(index);
            if packet.first() == Some(&5) {
                setup = Some(index);
                break;
            }
            if OggVorbisCodec::is_audio(packet) {
                return Err(invalid_data("Paquet audio Vorbis avant la configuration"));
            }
        }
        if let Some(index) = setup {
            let decoder = VorbisDecoder::new(&identification, reader.packet(index), options.gapless)?;
            let codec = OggVorbisCodec::new(decoder);
            return Ok(Box::new(OggDecoder::new(reader, codec, origin, page, options)?));
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PendingPacket {
    index: usize,
    pts: i64,
    duration: u64,
    trim_start: u64,
    trim_end: u64,
    /// Échantillons perdus à masquer (le paquet `index` n'est pas décodé).
    lost: bool,
    /// Dernière tranche d'une perte : reconstruite avec la redondance du paquet `index`.
    fec: bool,
}

pub(crate) struct OggDecoder<C: OggPacketCodec> {
    reader: OggPacketReader,
    codec: C,
    origin: StreamOrigin,
    trims: bool,
    /// Première page contenant un paquet audio : position et position granulaire.
    audio_offset: u64,
    first_page_end: i64,
    /// Date du premier échantillon rendu par un décodage linéaire.
    first_ts: i64,
    total: Option<u64>,
    /// Paquets audio de la page courante, datés.
    pending: Vec<PendingPacket>,
    next: usize,
    /// Fin de la dernière page contenant un paquet audio.
    previous_end: Option<i64>,
    /// Aucune page contenant un paquet audio n'a encore été lue depuis le début.
    initial: bool,
    finished: bool,
    /// Après un déplacement : chercher la page d'ancrage.
    anchoring: bool,
    /// Après un déplacement : écarter les échantillons datés avant.
    skip_before: Option<i64>,
}

impl<C: OggPacketCodec> OggDecoder<C> {
    /// `page` : page courante du lecteur, dont les paquets n'ont pas encore été traités.
    fn new(
        reader: OggPacketReader,
        codec: C,
        origin: StreamOrigin,
        page: OggPage,
        options: DecoderOptions,
    ) -> io::Result<Self> {
        let mut decoder = Self {
            reader,
            codec,
            origin,
            trims: C::TRIMS && options.gapless,
            audio_offset: origin.data_offset,
            first_page_end: 0,
            first_ts: 0,
            total: None,
            pending: Vec::new(),
            next: 0,
            previous_end: None,
            initial: true,
            finished: false,
            anchoring: false,
            skip_before: None,
        };
        let mut page = page;
        loop {
            decoder.load_page(&page);
            if let Some(first) = decoder.pending.first() {
                decoder.audio_offset = page.offset;
                decoder.first_page_end = page.header.granule as i64;
                let skipped = if decoder.trims { first.trim_start } else { 0 };
                decoder.first_ts = first.pts.saturating_add(skipped as i64);
                if decoder.trims && C::GRANULE_DELAY && decoder.first_ts < 0 {
                    // Speex : délai de l'encodeur, échantillons datés avant zéro.
                    decoder.first_ts = 0;
                    decoder.skip_before = Some(0);
                }
                let initial = if decoder.trims { decoder.codec.initial_skip() } else { 0 };
                if initial > 0 {
                    // Pré-saut Opus, délai du décodeur Speex : peut couvrir plusieurs paquets.
                    decoder.first_ts = decoder.first_ts.saturating_add(initial as i64);
                    decoder.skip_before = Some(decoder.first_ts);
                }
                break;
            }
            if decoder.finished {
                break;
            }
            match decoder.reader.next_page()? {
                OggStreamEvent::Page(next) => page = next,
                OggStreamEvent::Chained | OggStreamEvent::End => {
                    decoder.finished = true;
                    break;
                }
            }
        }
        if let Some(granule) = origin.last_granule {
            decoder.total = Some((granule as i64).saturating_sub(decoder.first_ts).max(0) as u64);
        }
        Ok(decoder)
    }

    /// Date les paquets audio de la page lue (algorithme de Symphonia).
    fn load_page(&mut self, page: &OggPage) {
        self.pending.clear();
        self.next = 0;
        if page.header.last {
            self.finished = true;
        }
        let mut total_duration = 0u64;
        let mut total_discard = 0u64;
        let mut dated = true;
        for index in 0..self.reader.packet_count() {
            let packet = self.reader.packet(index);
            if !C::is_audio(packet) {
                continue;
            }
            let (duration, discard) = self.codec.packet_duration(packet);
            dated &= duration > 0;
            total_duration = total_duration.saturating_add(duration);
            total_discard = total_discard.saturating_add(discard);
            self.pending.push(PendingPacket {
                index,
                duration,
                trim_start: discard,
                ..PendingPacket::default()
            });
        }
        if self.pending.is_empty() {
            return;
        }
        let end = page.header.granule as i64;
        let start = match self.previous_end {
            Some(previous) if C::CONCEALS_GAPS && dated => {
                let expected = end.saturating_sub(total_duration as i64);
                let gap = expected.saturating_sub(previous);
                if gap > 0 && gap as u64 <= MAX_CONCEALED_GAP {
                    self.queue_loss(previous, gap as u64);
                    expected
                } else {
                    previous
                }
            }
            Some(previous) => previous,
            None if self.initial && page.header.last && !C::GRANULE_DELAY => {
                // Flux d'une seule page : sa position est la durée utile, le surplus est du
                // remplissage de fin si le flux commence à zéro.
                match total_discard.checked_add(end as u64) {
                    Some(useful) if total_duration >= useful => (total_discard as i64).saturating_neg(),
                    _ => end.saturating_sub(total_duration as i64),
                }
            }
            None => end.saturating_sub(total_duration as i64),
        };
        self.initial = false;
        self.previous_end = Some(end);
        let mut next = start;
        for packet in self.pending.iter_mut().filter(|packet| !packet.lost) {
            packet.pts = next;
            next = next.saturating_add(packet.duration as i64);
            let remaining = packet.duration.saturating_sub(packet.trim_start);
            if next > end {
                packet.trim_end = (next.abs_diff(end)).min(remaining);
            }
        }
    }

    /// Place en tête des paquets de la page une perte de `gap` échantillons datée de `pts`,
    /// par tranches ; la dernière utilise la redondance du premier paquet de la page.
    fn queue_loss(&mut self, pts: i64, gap: u64) {
        let Some(first) = self.pending.first().map(|packet| packet.index) else {
            return;
        };
        let chunks = gap.div_ceil(CONCEALED_CHUNK);
        let losses = (0..chunks).map(|chunk| {
            let offset = chunk * CONCEALED_CHUNK;
            PendingPacket {
                index: first,
                pts: pts.saturating_add(offset as i64),
                duration: (gap - offset).min(CONCEALED_CHUNK),
                lost: true,
                fec: chunk + 1 == chunks,
                ..PendingPacket::default()
            }
        });
        self.pending.splice(0..0, losses);
    }

    /// Ancrage après un déplacement : le dernier paquet audio complet de la page date la
    /// suite (position granulaire) et amorce le décodeur sans rien rendre.
    fn anchor_page(&mut self, page: &OggPage) -> io::Result<()> {
        if page.header.last {
            self.finished = true;
        }
        let Some(last) = (0..self.reader.packet_count())
            .rev()
            .find(|&index| C::is_audio(self.reader.packet(index)))
        else {
            return Ok(());
        };
        let end = page.header.granule as i64;
        if self.skip_before.is_some_and(|target| end > target) {
            // Ancrage trop tardif (paquet à cheval sur la cible) : reprise depuis le début.
            self.finished = false;
            return self.restart();
        }
        self.anchoring = false;
        self.initial = false;
        self.previous_end = Some(end);
        self.codec.reset_durations();
        let packet = self.reader.packet(last);
        self.codec.packet_duration(packet);
        if C::PRE_ROLL {
            let _ = self.codec.decode(packet);
        }
        Ok(())
    }

    fn restart(&mut self) -> io::Result<()> {
        self.reader
            .reposition(self.origin.data_offset, Some(self.origin.bos_sequence))?;
        self.codec.reset();
        self.codec.reset_durations();
        self.pending.clear();
        self.next = 0;
        self.previous_end = None;
        self.initial = true;
        self.finished = false;
        self.anchoring = false;
        Ok(())
    }

    /// Première page du flux, à partir de `from` et avant `limit`, qui termine un paquet.
    fn probe(&mut self, from: u64, limit: u64) -> io::Result<Option<(u64, i64)>> {
        let pages = self.reader.pages();
        pages.reposition(from)?;
        while let Some(page) = pages.next_page()? {
            if page.offset >= limit || page.header.first {
                break;
            }
            if page.header.serial == self.origin.serial && page.header.granule != OGG_NO_GRANULE {
                return Ok(Some((page.offset, page.header.granule as i64)));
            }
        }
        Ok(None)
    }

    /// Dernière page terminée avant `target` et contenant un paquet complet.
    fn find_anchor(&mut self, target: i64) -> io::Result<Option<u64>> {
        let mut low = self.audio_offset;
        let mut high = self.reader.pages().file_len();
        while high - low > BISECTION_STOP {
            let middle = low + (high - low) / 2;
            match self.probe(middle, high)? {
                Some((offset, granule)) if granule <= target && offset > low => low = offset,
                _ => high = middle,
            }
        }
        let pages = self.reader.pages();
        pages.reposition(low)?;
        let mut anchor = None;
        while let Some(page) = pages.next_page()? {
            let header = page.header;
            if header.first {
                break;
            }
            if header.serial != self.origin.serial || header.granule == OGG_NO_GRANULE {
                continue;
            }
            if header.granule as i64 > target {
                break;
            }
            let complete = completed_packets(header.lacing(pages.page_bytes()));
            if complete > usize::from(header.continued) {
                anchor = Some(page.offset);
            }
        }
        Ok(anchor)
    }

    fn seek_to(&mut self, target: u64) -> io::Result<u64> {
        let target_ts = self.first_ts.saturating_add(target.min(i64::MAX as u64) as i64);
        self.skip_before = Some(target_ts);
        // Pré-roulage (Opus) : l'ancrage précède la cible pour que le décodeur converge.
        let anchor_ts = target_ts.saturating_sub(C::PRE_ROLL_FRAMES as i64);
        if anchor_ts >= self.first_page_end {
            self.reader.pages().set_chunk(OGG_PROBE_CHUNK);
            let anchor = self.find_anchor(anchor_ts);
            self.reader.pages().set_chunk(OGG_STREAM_CHUNK);
            if let Some(offset) = anchor? {
                self.reader.reposition(offset, None)?;
                self.codec.reset();
                self.pending.clear();
                self.next = 0;
                self.previous_end = None;
                self.initial = false;
                self.finished = false;
                self.anchoring = true;
                return Ok(target);
            }
        }
        self.restart()?;
        Ok(target)
    }
}

impl<C: OggPacketCodec + 'static> AudioDecoder for OggDecoder<C> {
    fn spec(&self) -> AudioSpec {
        self.codec.spec()
    }

    fn total_frames(&self) -> Option<u64> {
        self.total
    }

    fn next_block(&mut self) -> io::Result<Option<AudioBlock<'_>>> {
        loop {
            if self.next < self.pending.len() {
                let packet = self.pending[self.next];
                self.next += 1;
                let block = if packet.lost {
                    let next = packet.fec.then(|| self.reader.packet(packet.index));
                    match self.codec.conceal(packet.duration as usize, next) {
                        Some(block) => block,
                        None => continue,
                    }
                } else {
                    // Paquet indécodable : sauté, comme le fait le lecteur de Symphonia.
                    let Ok(block) = self.codec.decode(self.reader.packet(packet.index)) else {
                        continue;
                    };
                    block
                };
                let frames = block.frames;
                let (mut start, end) = if self.trims {
                    let end = frames.saturating_sub(packet.trim_end as usize);
                    ((packet.trim_start as usize).min(end), end)
                } else {
                    (0, frames)
                };
                if let Some(target) = self.skip_before {
                    let first = packet.pts.saturating_add(start as i64);
                    let skip = target.saturating_sub(first).clamp(0, (end - start) as i64) as usize;
                    start += skip;
                    if start < end {
                        self.skip_before = None;
                    }
                }
                if start >= end {
                    continue;
                }
                if start > 0 {
                    self.codec.discard_front(start, end);
                }
                return Ok(Some(self.codec.block(end - start)));
            }
            if self.finished {
                return Ok(None);
            }
            match self.reader.next_page()? {
                OggStreamEvent::Page(page) => {
                    if self.anchoring {
                        self.anchor_page(&page)?;
                    } else {
                        self.load_page(&page);
                    }
                }
                OggStreamEvent::Chained | OggStreamEvent::End => self.finished = true,
            }
        }
    }

    fn seek(&mut self, frame: u64) -> io::Result<u64> {
        let target = self.total.map_or(frame, |total| frame.min(total));
        self.seek_to(target)
    }
}

#[cfg(test)]
#[path = "ogg_decoder_tests.rs"]
mod tests;
