//! En-têtes Musepack. SV7 : `MP+` et la version, puis des champs lus dans des mots de 32 bits
//! petit-boutistes parcourus bit à bit depuis le bit de poids fort ; les trames suivent sans
//! alignement. SV8 : `MPCK` puis des paquets (clé de deux lettres, taille variable) : `SH`
//! (caractéristiques), `RG`, `EI`, `SO`, `ST`, puis les paquets audio `AP` jusqu'à `SE`. Un tag
//! ID3v2 initial est sauté.

use crate::decoder::{invalid_data, unsupported};
use crate::tags::id3_detector::skip_id3_tag;
use crate::util::crc32::crc32;
use std::io::{self, Read, Seek, SeekFrom};

/// Échantillons par trame et par canal.
pub(crate) const FRAME_LENGTH: u64 = 1152;
/// Retard du banc de synthèse, retiré en tête de flux.
pub(crate) const SYNTH_DELAY: u64 = 481;

const SAMPLE_RATES: [u32; 4] = [44_100, 48_000, 37_800, 32_000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MusepackVersion {
    /// Début du flux de mots (après `MP+` et la version), position du premier bit de trame,
    /// nombre de trames.
    Sv7 { words_offset: u64, first_bit: u64, frames: u64 },
    /// Position du premier paquet audio et `log2` des trames par paquet.
    Sv8 { first_packet: u64, block_power: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MusepackHeader {
    pub version: MusepackVersion,
    pub sample_rate: u32,
    pub channels: u16,
    /// SV7 : plus haute sous-bande codée ; SV8 : nombre de sous-bandes.
    pub max_band: usize,
    pub mid_side: bool,
    /// Échantillons du flux, silence initial compris (comme libmpcdec).
    pub samples: u64,
    /// Silence ajouté par l'encodeur en tête (SV8).
    pub initial_silence: u64,
}

/// Lecture MSB-first d'une tranche, pour les champs d'en-tête.
struct FieldReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl FieldReader<'_> {
    fn read(&mut self, count: u32) -> u64 {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.bytes.get(self.bit / 8).copied().unwrap_or(0);
            value = (value << 1) | u64::from((byte >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        value
    }

    /// Taille variable SV8 : groupes de 7 bits, bit fort de continuation.
    fn read_size(&mut self) -> u64 {
        let mut size = 0u64;
        for _ in 0..9 {
            let byte = self.read(8);
            size = (size << 7) | (byte & 0x7F);
            if byte & 0x80 == 0 {
                break;
            }
        }
        size
    }
}

/// Mots de 32 bits petit-boutistes remis dans l'ordre de lecture (SV7).
pub(crate) fn swap_words(bytes: &mut [u8]) {
    for word in bytes.as_chunks_mut::<4>().0 {
        word.reverse();
    }
}

/// En-tête de paquet SV8 : clé, longueur de l'en-tête et longueur du contenu.
pub(crate) fn parse_packet_header(bytes: &[u8]) -> Option<([u8; 2], usize, u64)> {
    let key = [*bytes.first()?, *bytes.get(1)?];
    if !key.iter().all(u8::is_ascii_uppercase) {
        return None;
    }
    let mut size = 0u64;
    let mut length = 2;
    loop {
        let byte = *bytes.get(length)?;
        length += 1;
        size = (size << 7) | u64::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            break;
        }
        if length > 11 {
            return None;
        }
    }
    // La taille annoncée inclut la clé et le champ de taille.
    Some((key, length, size.checked_sub(length as u64)?))
}

pub(crate) fn read_musepack_header<R: Read + Seek>(source: &mut R) -> io::Result<MusepackHeader> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut probe = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut probe)?;
    skip_id3_tag(source, &mut probe)?;
    let start = source.stream_position()? - probe.len() as u64;
    source.seek(SeekFrom::Start(start))?;
    let mut magic = [0u8; 4];
    source.read_exact(&mut magic)?;
    if &magic[..3] == b"MP+" {
        if magic[3] & 0x0F != 7 {
            return Err(unsupported("Version Musepack antérieure à SV7 non prise en charge"));
        }
        let mut fields = [0u8; 24];
        source.read_exact(&mut fields)?;
        swap_words(&mut fields);
        let mut reader = FieldReader { bytes: &fields, bit: 0 };
        let frames = reader.read(32);
        reader.read(1); // stéréo d'intensité, inutilisée
        let mid_side = reader.read(1) != 0;
        let max_band = reader.read(6) as usize;
        reader.read(4 + 2); // profil, lien
        let sample_rate = SAMPLE_RATES[reader.read(2) as usize];
        reader.read(16 + 64); // niveau maximal, ReplayGain
        let gapless = reader.read(1) != 0;
        let last = reader.read(11);
        reader.read(1 + 19 + 8); // recherche rapide, inutilisé, version de l'encodeur
        if max_band == 0 || max_band >= 32 || last > FRAME_LENGTH {
            return Err(invalid_data("En-tête Musepack SV7 invalide"));
        }
        let last = if last == 0 { FRAME_LENGTH } else { last };
        let total = frames * FRAME_LENGTH;
        let samples = if gapless { total.saturating_sub(FRAME_LENGTH - last) } else { total.saturating_sub(SYNTH_DELAY) };
        return Ok(MusepackHeader {
            version: MusepackVersion::Sv7 { words_offset: start + 4, first_bit: reader.bit as u64, frames },
            sample_rate,
            channels: 2,
            max_band,
            mid_side,
            samples,
            initial_silence: 0,
        });
    }
    if &magic != b"MPCK" {
        return Err(invalid_data("Signature Musepack absente"));
    }
    // Paquets SV8 jusqu'au premier paquet audio.
    let mut position = start + 4;
    let mut header = None;
    loop {
        let mut bytes = [0u8; 12];
        source.seek(SeekFrom::Start(position))?;
        let available = (file_len.saturating_sub(position)).min(12) as usize;
        source.read_exact(&mut bytes[..available])?;
        let (key, header_len, size) =
            parse_packet_header(&bytes[..available]).ok_or_else(|| invalid_data("Paquet Musepack SV8 invalide"))?;
        match &key {
            b"AP" => break,
            b"SE" => return Err(invalid_data("Flux Musepack SV8 sans audio")),
            b"SH" => {
                if size > 64 {
                    return Err(invalid_data("En-tête Musepack SV8 invalide"));
                }
                let mut payload = vec![0u8; size as usize];
                source.seek(SeekFrom::Start(position + header_len as u64))?;
                source.read_exact(&mut payload)?;
                header = Some(parse_sv8_stream_header(&payload)?);
            }
            _ => {}
        }
        position += header_len as u64 + size;
        if position >= file_len {
            return Err(invalid_data("Flux Musepack SV8 sans audio"));
        }
    }
    let (sample_rate, channels, max_band, mid_side, samples, initial_silence, block_power) =
        header.ok_or_else(|| invalid_data("En-tête Musepack SV8 absent"))?;
    Ok(MusepackHeader {
        version: MusepackVersion::Sv8 { first_packet: position, block_power },
        sample_rate,
        channels,
        max_band,
        mid_side,
        samples,
        initial_silence,
    })
}

type Sv8Fields = (u32, u16, usize, bool, u64, u64, u32);

/// Paquet `SH` : CRC-32 du reste, version, durée, silence initial, fréquence, sous-bandes,
/// canaux, stéréo milieu/côté, trames par paquet.
fn parse_sv8_stream_header(payload: &[u8]) -> io::Result<Sv8Fields> {
    if payload.len() < 8 {
        return Err(invalid_data("En-tête Musepack SV8 tronqué"));
    }
    if crc32(&payload[4..]) != u32::from_be_bytes(payload[..4].try_into().unwrap()) {
        return Err(invalid_data("CRC de l'en-tête Musepack SV8 incorrect"));
    }
    let mut reader = FieldReader { bytes: &payload[4..], bit: 0 };
    if reader.read(8) != 8 {
        return Err(unsupported("Version Musepack inconnue"));
    }
    let samples = reader.read_size();
    let initial_silence = reader.read_size();
    let rate_index = reader.read(3) as usize;
    let max_band = reader.read(5) as usize + 1;
    let channels = reader.read(4) as u16 + 1;
    let mid_side = reader.read(1) != 0;
    let block_power = reader.read(3) as u32 * 2;
    let sample_rate = SAMPLE_RATES.get(rate_index).copied().ok_or_else(|| invalid_data("Fréquence Musepack invalide"))?;
    if max_band >= 32 || channels > 2 {
        return Err(unsupported("Configuration Musepack SV8 non prise en charge"));
    }
    Ok((sample_rate, channels, max_band, mid_side, samples, initial_silence, block_power))
}
