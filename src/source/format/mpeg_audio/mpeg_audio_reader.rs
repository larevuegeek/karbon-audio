//! Lecture d'un flux MPEG Audio brut (.mp1, .mp2, .mp3) : trames successives depuis le fichier.
//!
//! Le flux n'a ni conteneur ni horodatage : chaque trame commence par un mot de synchronisation
//! et sa longueur se déduit de l'en-tête. La lecture suit les mêmes règles que le lecteur de
//! référence (Symphonia) pour obtenir exactement la même suite de trames :
//! - saut des tags ID3v2 initiaux, puis recherche de la première trame suivie d'un en-tête ;
//! - première trame « stricte » : l'en-tête suivant doit être semblable, sinon on avance d'un octet ;
//! - trames suivantes : synchronisation sur tout en-tête valide, sans autre contrôle ;
//! - une trame Xing/Info/VBRI n'est jamais rendue comme audio ; la première renseigne la durée,
//!   le délai et le remplissage de l'encodeur (extension LAME).
//! Les tags de fin (ID3v1, APEv2, Lyrics3v2) sont ignorés : aucune trame n'y commence.

use super::mpeg_audio_measure::{MpegMeasure, MpegSpan, measure_if_needed};
use crate::decoder::ReadSeek;
use crate::decoder::stream_input::STREAM_READ;
use crate::decoder::mpeg_audio::{
    ChannelMode, FrameHeader, HEADER_LEN, MpegVersion, has_valid_fields, is_sync_word,
};
use crate::tags::id3_detector::skip_id3_tag;
use crate::tags::{ID3V1_HEAD, is_id3v1};
use std::io::{self, Read, SeekFrom};

/// Lecture séquentielle par tranches d'1 Mio : peu d'appels, adapté aux NAS et partages réseau.
const STREAM_CHUNK: usize = 1 << 20;
/// Lecture courte pendant un déplacement.
pub(crate) const PROBE_CHUNK: usize = 64 << 10;

/// Informations de l'en-tête Xing/Info (et de son extension LAME) ou VBRI.
#[derive(Debug, Clone, Default)]
pub(crate) struct MpegStreamInfo {
    /// Nombre de trames audio annoncé par Xing/Info (trame d'information exclue).
    pub(crate) xing_frames: Option<u32>,
    /// Table de 100 positions relatives (Xing), pour une estimation de position.
    pub(crate) xing_toc: Option<[u8; 100]>,
    /// Marque « Info » : débit constant, la position se calcule mieux que par la table.
    pub(crate) constant_bitrate: bool,
    pub(crate) xing_bytes: Option<u32>,
    /// Nombre de trames annoncé par l'en-tête VBRI de Fraunhofer.
    pub(crate) vbri_frames: Option<u32>,
    /// Délai total à retirer au début : délai de l'encodeur + 529 échantillons de délai du
    /// décodeur (528 + 1), comme le calcule LAME.
    pub(crate) delay: u32,
    /// Remplissage à retirer à la fin.
    pub(crate) padding: u32,
}

/// Trame lue : son en-tête, sa position dans le fichier et sa place dans le tampon.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MpegFrame {
    pub(crate) header: FrameHeader,
    pub(crate) offset: u64,
    start: usize,
}

pub(crate) struct MpegAudioReader {
    source: Box<dyn ReadSeek>,
    file_len: u64,
    /// Aucune trame ne commence au-delà (début des tags de fin).
    data_end: u64,
    buffer: Vec<u8>,
    /// Début des octets non consommés dans `buffer`.
    start: usize,
    /// Position dans le fichier de `buffer[0]`.
    buffer_offset: u64,
    end_of_file: bool,
    chunk: usize,
    /// Flux au fil de l'eau : petites lectures, fin jamais lue d'avance.
    stream: bool,
    /// Première trame à décoder (après une éventuelle trame d'information).
    audio_offset: u64,
    /// En-tête de la première trame du flux (éventuellement la trame d'information).
    first_header: FrameHeader,
    info: MpegStreamInfo,
    /// Durée mesurée, quand l'index manque ou se trompe.
    measure: Option<MpegMeasure>,
    /// Flux en débit libre : longueur de base des trames, en slots.
    free_slots: Option<usize>,
}

#[inline(always)]
fn word_at(bytes: &[u8], position: usize) -> u32 {
    u32::from_be_bytes([
        bytes[position],
        bytes[position + 1],
        bytes[position + 2],
        bytes[position + 3],
    ])
}

impl MpegAudioReader {
    pub(crate) fn open(source: Box<dyn ReadSeek>) -> io::Result<Self> {
        Self::open_with(source, false)
    }

    /// `stream` : flux (radio, fichier en téléchargement) ; sa longueur, si elle est
    /// inconnue, vaut `u64::MAX` et les tags de fin ne sont pas cherchés.
    pub(crate) fn open_with(mut source: Box<dyn ReadSeek>, stream: bool) -> io::Result<Self> {
        let file_len = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let mut header = Vec::with_capacity(16);
        (&mut source).take(16).read_to_end(&mut header)?;
        skip_id3_tag(&mut source, &mut header)?;
        let start = source.stream_position()? - header.len() as u64;
        let data_end = if stream { file_len } else { trailing_tags_start(&mut source, file_len, start)? };

        let mut reader = Self {
            source,
            file_len,
            data_end,
            buffer: Vec::new(),
            start: 0,
            buffer_offset: start,
            end_of_file: false,
            chunk: if stream { STREAM_READ } else { STREAM_CHUNK },
            stream,
            audio_offset: start,
            // Provisoire : remplacé par l'en-tête de la première trame trouvée.
            first_header: FrameHeader {
                version: MpegVersion::Mpeg1,
                layer: 3,
                has_crc: false,
                bitrate: 128_000,
                sample_rate: 44_100,
                sample_rate_index: 0,
                mode: ChannelMode::Stereo,
                mode_extension: 0,
                frame_len: 417,
            },
            info: MpegStreamInfo::default(),
            measure: None,
            free_slots: None,
        };
        reader.reposition(start)?;
        let first = match reader.find_first_frame() {
            Ok(frame) => frame,
            Err(error) => {
                // Aucun flux à débit indexé : peut-être un flux en débit libre.
                reader.reposition(start)?;
                if !reader.find_free_format()? {
                    return Err(error);
                }
                reader.reposition(start)?;
                reader.find_first_frame()?
            }
        };
        reader.first_header = first.header;
        let after = first.offset + first.header.frame_len as u64;
        let data = reader.frame_data(&first);
        if let Some(info) = read_info_tag(data, &first.header) {
            reader.info = info;
            reader.audio_offset = after;
        } else if let Some(frames) = read_vbri_tag(data, &first.header) {
            reader.info.vbri_frames = Some(frames);
            reader.audio_offset = after;
        } else {
            reader.audio_offset = first.offset;
        }
        let audio_offset = reader.audio_offset;
        if !stream && reader.free_slots.is_none() {
            let span = MpegSpan { tag: first.offset, start: audio_offset, end: data_end };
            reader.measure = measure_if_needed(&mut reader.source, &span, &first.header, &reader.info)?;
            if reader.measure.is_some() {
                reader.info = MpegStreamInfo { delay: reader.info.delay, ..MpegStreamInfo::default() };
            }
        }
        reader.reposition(audio_offset)?;
        Ok(reader)
    }

    pub(crate) fn info(&self) -> &MpegStreamInfo {
        &self.info
    }

    pub(crate) fn measure(&self) -> Option<&MpegMeasure> {
        self.measure.as_ref()
    }

    pub(crate) fn first_header(&self) -> &FrameHeader {
        &self.first_header
    }

    /// Fin des données audio (début des tags de fin).
    pub(crate) fn data_end(&self) -> u64 {
        self.data_end
    }

    pub(crate) fn audio_offset(&self) -> u64 {
        self.audio_offset
    }

    pub(crate) fn set_chunk(&mut self, chunk: usize) {
        self.chunk = if self.stream { STREAM_READ } else { chunk.max(4096) };
    }

    pub(crate) fn restore_chunk(&mut self) {
        self.chunk = if self.stream { STREAM_READ } else { STREAM_CHUNK };
    }

    /// Longueur inconnue (flux sans taille annoncée).
    pub(crate) fn is_unbounded(&self) -> bool {
        self.file_len == u64::MAX
    }

    /// Octets complets de la trame (en-tête compris) ; valides jusqu'à la lecture suivante.
    pub(crate) fn frame_data(&self, frame: &MpegFrame) -> &[u8] {
        &self.buffer[frame.start..frame.start + frame.header.frame_len]
    }

    /// En-tête de la trame suivante s'il est déjà dans le tampon (aucune lecture, la dernière
    /// trame rendue reste valide).
    pub(crate) fn buffered_header(&self) -> Option<FrameHeader> {
        let bytes = self.buffer.get(self.start..self.start + HEADER_LEN)?;
        FrameHeader::parse_with(word_at(bytes, 0), self.free_slots)
    }

    /// Reprend la lecture à `offset`, qui doit être un début de trame ou une zone à synchroniser.
    pub(crate) fn reposition(&mut self, offset: u64) -> io::Result<()> {
        let offset = offset.min(self.file_len);
        self.source.seek(SeekFrom::Start(offset))?;
        self.buffer.clear();
        self.start = 0;
        self.buffer_offset = offset;
        self.end_of_file = offset >= self.file_len;
        Ok(())
    }

    /// Se cale sur la première trame fiable à partir de `offset`, quelconque (en-tête
    /// semblable à celui du flux, suivi d'un autre). Rend sa position ; la prochaine trame
    /// lue est celle-là. `None` : aucune avant la fin des données.
    pub(crate) fn resync(&mut self, offset: u64) -> io::Result<Option<u64>> {
        self.reposition(offset)?;
        loop {
            let Some(frame) = self.read_raw_frame()? else {
                return Ok(None);
            };
            self.start = self.index_of(frame.offset);
            let length = frame.header.frame_len;
            let mut reliable = frame.header.is_similar(&self.first_header);
            if reliable && self.ensure(self.start, length + HEADER_LEN)? {
                let word = word_at(&self.buffer, self.start + length);
                reliable = is_sync_word(word) && FrameHeader::parse_with(word, self.free_slots).is_some_and(|next| next.is_similar(&frame.header));
            }
            if reliable {
                return Ok(Some(frame.offset));
            }
            self.start += 1;
        }
    }

    /// Position dans le fichier du prochain octet à examiner.
    pub(crate) fn position(&self) -> u64 {
        self.buffer_offset + self.start as u64
    }

    /// Ajoute une tranche au tampon ; renvoie `false` en fin de fichier.
    fn fill(&mut self) -> io::Result<bool> {
        if self.end_of_file {
            return Ok(false);
        }
        if self.start > 0 && self.start >= self.buffer.len() / 2 {
            self.buffer.drain(..self.start);
            self.buffer_offset += self.start as u64;
            self.start = 0;
        }
        // Lecture directe dans la capacité libre, sans remise à zéro préalable du tampon.
        let loaded = self.buffer_offset + self.buffer.len() as u64;
        let wanted = (self.chunk as u64).min(self.file_len.saturating_sub(loaded)) as usize;
        if wanted == 0 {
            self.end_of_file = true;
            return Ok(false);
        }
        self.buffer.reserve(wanted);
        let read = (&mut self.source)
            .take(wanted as u64)
            .read_to_end(&mut self.buffer)?;
        if read < wanted {
            self.end_of_file = true;
        }
        Ok(read > 0)
    }

    /// Garantit `count` octets disponibles à partir de `position` (indice du tampon) ;
    /// renvoie `false` si le fichier se termine avant.
    fn ensure(&mut self, position: usize, count: usize) -> io::Result<bool> {
        // `position` est relatif au tampon : le décaler si `fill` compacte le tampon.
        let absolute = self.buffer_offset + position as u64;
        while (self.buffer_offset + self.buffer.len() as u64) < absolute + count as u64 {
            if !self.fill()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn index_of(&self, absolute: u64) -> usize {
        (absolute - self.buffer_offset) as usize
    }

    /// Prochain mot synchronisé aux champs valides à partir de la position courante, comme le
    /// fait le lecteur de référence octet par octet. Ne dépasse pas le début des tags de fin.
    fn sync(&mut self) -> io::Result<Option<u32>> {
        loop {
            if self.position() + HEADER_LEN as u64 > self.data_end {
                return Ok(None);
            }
            if !self.ensure(self.start, HEADER_LEN)? {
                return Ok(None);
            }
            // Recherche rapide de l'octet 0xFF dans les octets déjà lus.
            let limit = self.buffer.len() - (HEADER_LEN - 1);
            let mut position = self.start;
            while position < limit {
                if self.buffer[position] == 0xFF {
                    let word = word_at(&self.buffer, position);
                    if is_sync_word(word) && has_valid_fields(word) {
                        self.start = position;
                        if self.position() + HEADER_LEN as u64 > self.data_end {
                            return Ok(None);
                        }
                        return Ok(Some(word));
                    }
                }
                position += 1;
            }
            self.start = limit;
            if !self.fill()? {
                return Ok(None);
            }
        }
    }

    /// Trame suivante sans contrôle de la suivante, ni filtrage des trames d'information.
    fn read_raw_frame(&mut self) -> io::Result<Option<MpegFrame>> {
        loop {
            let Some(word) = self.sync()? else {
                self.start = self.buffer.len();
                return Ok(None);
            };
            let Some(header) = FrameHeader::parse_with(word, self.free_slots) else {
                // En-tête refusé (débit libre…) : ses quatre octets sont abandonnés.
                self.start += HEADER_LEN;
                continue;
            };
            if !self.ensure(self.start, header.frame_len)? {
                // Trame tronquée en fin de fichier : fin du flux.
                self.start = self.buffer.len();
                return Ok(None);
            }
            let frame = MpegFrame {
                header,
                offset: self.position(),
                start: self.start,
            };
            self.start += header.frame_len;
            return Ok(Some(frame));
        }
    }

    /// Trame audio suivante ; les trames Xing/Info/VBRI rencontrées en cours de flux (fichiers
    /// concaténés) sont ignorées.
    pub(crate) fn next_frame(&mut self) -> io::Result<Option<MpegFrame>> {
        loop {
            let Some(frame) = self.read_raw_frame()? else {
                return Ok(None);
            };
            let data = self.frame_data(&frame);
            let skip = if is_maybe_info_tag(data, &frame.header) {
                read_info_tag(data, &frame.header).is_some()
            } else {
                read_vbri_tag(data, &frame.header).is_some()
            };
            if !skip {
                return Ok(Some(frame));
            }
        }
    }

    /// Recherche de la première trame : en-tête valide suivi d'un mot synchronisé et valide
    /// (règle de la sonde), puis lecture stricte (en-tête suivant semblable).
    fn find_first_frame(&mut self) -> io::Result<MpegFrame> {
        loop {
            if !self.ensure(self.start, 2)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Aucune trame MPEG Audio trouvée",
                ));
            }
            let found = self.buffer[self.start..].windows(2).position(|pair| {
                pair[0] == 0xFF
                    && pair[1] & 0xE0 == 0xE0
                    && (pair[1] >> 3) & 3 != 1
                    && (pair[1] >> 1) & 3 != 0
            });
            let Some(found) = found else {
                self.start = self.buffer.len() - 1;
                if !self.fill()? {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Aucune trame MPEG Audio trouvée",
                    ));
                }
                continue;
            };
            self.start += found;
            if self.probe_score()? {
                break;
            }
            self.start += 1;
        }
        loop {
            let Some(frame) = self.read_raw_frame()? else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Aucune trame MPEG Audio complète",
                ));
            };
            // Revenir au début de la trame : le tampon la conserve pendant le contrôle.
            self.start = self.index_of(frame.offset);
            let length = frame.header.frame_len;
            if self.ensure(self.start, length + HEADER_LEN)? {
                let word = word_at(&self.buffer, self.start + length);
                let similar = is_sync_word(word)
                    && FrameHeader::parse_with(word, self.free_slots)
                        .is_some_and(|following| following.is_similar(&frame.header));
                if !similar {
                    // Synchronisation probablement sur des données parasites : un octet plus loin.
                    self.start += 1;
                    continue;
                }
            }
            let frame = MpegFrame {
                start: self.start,
                ..frame
            };
            self.start += length;
            return Ok(frame);
        }
    }

    /// En-tête valide à la position courante et en-tête synchronisé lisible juste après la trame.
    fn probe_score(&mut self) -> io::Result<bool> {
        if !self.ensure(self.start, HEADER_LEN)? {
            return Ok(false);
        }
        let Some(header) =
            FrameHeader::parse_with(word_at(&self.buffer, self.start), self.free_slots)
        else {
            return Ok(false);
        };
        if !self.ensure(self.start, header.frame_len + HEADER_LEN)? {
            // Trame unique se terminant exactement à la fin des données : acceptée.
            let end = self.position() + header.frame_len as u64;
            return Ok(end == self.file_len || end == self.data_end);
        }
        let word = word_at(&self.buffer, self.start + header.frame_len);
        Ok(is_sync_word(word) && FrameHeader::parse_with(word, self.free_slots).is_some())
    }

    /// Cherche un flux en débit libre : trois en-têtes de mêmes champs fixes (débit 0) dont
    /// l'écart donne la longueur de base des trames. Renseigne `free_slots`.
    fn find_free_format(&mut self) -> io::Result<bool> {
        // Champs fixes : synchronisation, version, layer, CRC, débit et fréquence.
        const FIXED: u32 = 0xFFFF_FC00;
        const SEARCH: usize = 8192;
        loop {
            let Some(word) = self.sync()? else {
                return Ok(false);
            };
            if (word >> 12) & 0xF == 0 {
                // En fin de fichier, on se contente des octets disponibles.
                self.ensure(self.start, SEARCH)?;
                let available = (self.buffer.len() - self.start).min(SEARCH);
                let slot = if (word >> 17) & 3 == 3 { 4 } else { 1 };
                let padding = ((word >> 9) & 1) as usize;
                for distance in (24..available.saturating_sub(HEADER_LEN)).step_by(slot) {
                    let second = word_at(&self.buffer, self.start + distance);
                    if second & FIXED != word & FIXED || distance / slot <= padding {
                        continue;
                    }
                    let slots = distance / slot - padding;
                    let next = distance + (slots + ((second >> 9) & 1) as usize) * slot;
                    if next + HEADER_LEN <= available
                        && word_at(&self.buffer, self.start + next) & FIXED == word & FIXED
                    {
                        self.free_slots = Some(slots);
                        return Ok(true);
                    }
                }
            }
            self.start += 1;
        }
    }
}

/// Début des tags de fin (ID3v1, APEv2, Lyrics3v2), ou la fin du fichier.
fn trailing_tags_start(
    source: &mut Box<dyn ReadSeek>,
    file_len: u64,
    audio_start: u64,
) -> io::Result<u64> {
    let mut end = file_len;
    for _ in 0..4 {
        let before = end;
        // ID3v1 : 128 octets commençant par « TAG ».
        if end >= audio_start + 128 && is_id3v1(&read_at(source, end - 128, ID3V1_HEAD)?) {
            end -= 128;
        }
        // APEv2 : pied de 32 octets « APETAGEX », taille (pied compris), drapeaux.
        if end >= audio_start + 32 {
            let footer = read_at(source, end - 32, 32)?;
            if footer.starts_with(b"APETAGEX") {
                let size = u64::from(u32::from_le_bytes(footer[12..16].try_into().unwrap()));
                let flags = u32::from_le_bytes(footer[20..24].try_into().unwrap());
                let total = size + if flags & 0x8000_0000 != 0 { 32 } else { 0 };
                if total >= 32 && end - audio_start >= total {
                    end -= total;
                }
            }
        }
        // Lyrics3v2 : taille sur 6 chiffres puis « LYRICS200 ».
        if end >= audio_start + 15 {
            let trailer = read_at(source, end - 15, 15)?;
            if &trailer[6..] == b"LYRICS200" {
                let size = std::str::from_utf8(&trailer[..6])
                    .ok()
                    .and_then(|text| text.parse::<u64>().ok());
                if let Some(size) = size
                    && end - audio_start >= size + 15
                {
                    end -= size + 15;
                }
            }
        }
        if end == before {
            break;
        }
    }
    Ok(end)
}

fn read_at(source: &mut Box<dyn ReadSeek>, offset: u64, count: usize) -> io::Result<Vec<u8>> {
    source.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; count];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

const XING: &[u8; 4] = b"Xing";
const INFO: &[u8; 4] = b"Info";

/// Contrôle rapide : identifiant Xing/Info après l'information annexe, elle-même nulle.
fn is_maybe_info_tag(data: &[u8], header: &FrameHeader) -> bool {
    if header.layer != 3 {
        return false;
    }
    let offset = HEADER_LEN + header.side_info_len();
    if data.len() < offset + 8 {
        return false;
    }
    let id = &data[offset..offset + 4];
    (id == XING || id == INFO)
        && data[header.header_len()..offset]
            .iter()
            .all(|&byte| byte == 0)
}

/// Lecteur d'octets borné ; toute lecture hors limites invalide l'en-tête entier.
struct Bytes<'a> {
    data: &'a [u8],
    position: usize,
}

impl Bytes<'_> {
    fn take(&mut self, count: usize) -> Option<&[u8]> {
        let bytes = self
            .data
            .get(self.position..self.position.checked_add(count)?)?;
        self.position += count;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.position
    }
}

/// En-tête Xing/Info et extension LAME (délai et remplissage de l'encodeur).
pub(crate) fn read_info_tag(data: &[u8], header: &FrameHeader) -> Option<MpegStreamInfo> {
    if !is_maybe_info_tag(data, header) {
        return None;
    }
    let offset = HEADER_LEN + header.side_info_len();
    let mut bytes = Bytes {
        data,
        position: offset + 4,
    };
    let flags = bytes.u32()?;
    let mut info = MpegStreamInfo { constant_bitrate: data[offset..].starts_with(b"Info"), ..MpegStreamInfo::default() };
    if flags & 1 != 0 {
        info.xing_frames = Some(bytes.u32()?);
    }
    if flags & 2 != 0 {
        info.xing_bytes = Some(bytes.u32()?);
    }
    if flags & 4 != 0 {
        info.xing_toc = Some(bytes.take(100)?.try_into().ok()?);
    }
    if flags & 8 != 0 {
        bytes.u32()?;
    }
    // Extension LAME : les champs utiles tiennent dans les 24 premiers octets.
    if bytes.remaining() >= 24 {
        let encoder: [u8; 9] = bytes.take(9)?.try_into().ok()?;
        // Révision, passe-bas, crête et gains ReplayGain, drapeaux, débit moyen.
        bytes.take(1 + 1 + 4 + 2 + 2 + 1 + 1)?;
        let trim = bytes.take(3)?;
        let trim = (u32::from(trim[0]) << 16) | (u32::from(trim[1]) << 8) | u32::from(trim[2]);
        let known = matches!(&encoder[..4], b"LAME" | b"Lavf" | b"Lavc");
        let (delay, padding) = if known {
            (
                528 + 1 + (trim >> 12),
                (trim & 0xFFF).saturating_sub(528 + 1),
            )
        } else {
            (0, 0)
        };
        let mut valid = true;
        if bytes.remaining() >= 12 {
            // Drapeaux, gain MP3, préréglage, longueur et CRC de la musique.
            bytes.take(1 + 1 + 2 + 4 + 2)?;
            if header.has_crc || &encoder[..4] == b"LAME" {
                // CRC-16 du début de la trame jusqu'à ce champ ; 0 signifie « non calculé ».
                let crc_position = bytes.position;
                let stored = bytes.take(2)?;
                let stored = u16::from_be_bytes([stored[0], stored[1]]);
                valid = stored == 0 || stored == crc16_arc(&data[..crc_position]);
            }
        }
        if valid {
            info.delay = delay;
            info.padding = padding;
        }
    }
    Some(info)
}

/// En-tête VBRI de Fraunhofer, 32 octets après l'en-tête de trame ; renvoie le nombre de trames.
pub(crate) fn read_vbri_tag(data: &[u8], header: &FrameHeader) -> Option<u32> {
    const OFFSET: usize = HEADER_LEN + 32;
    if header.layer != 3 || data.len() < OFFSET + 26 || &data[OFFSET..OFFSET + 4] != b"VBRI" {
        return None;
    }
    if data[header.header_len()..OFFSET]
        .iter()
        .any(|&byte| byte != 0)
    {
        return None;
    }
    let mut bytes = Bytes {
        data,
        position: OFFSET + 4,
    };
    let version = bytes.take(2)?;
    if version != [0, 1] {
        return None;
    }
    // Délai et qualité, puis nombre d'octets.
    bytes.take(2 + 2 + 4)?;
    bytes.u32()
}

/// CRC-16/ARC (polynôme 0x8005 réfléchi, valeur initiale 0), utilisé par l'extension LAME.
pub(crate) fn crc16_arc(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

#[cfg(test)]
#[path = "mpeg_audio_reader_tests.rs"]
mod tests;
