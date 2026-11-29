//! Apple Core Audio Format (CAF) : en-tête `caff` (version 1), puis des chunks « type sur
//! 4 octets + taille signée sur 8 octets » big-endian. La taille −1 n'est permise que pour un
//! chunk `data` final, qui court alors jusqu'à la fin du fichier.
//!
//! - `desc` (obligatoire, en premier) : description du flux (AudioStreamBasicDescription) ;
//! - `kuki` : configuration du codec (cookie ALAC, descripteur ES de l'AAC…) ;
//! - `pakt` : table des paquets à taille ou durée variable, avec le délai de l'encodeur
//!   (amorce) et le remplissage final ; FFmpeg l'écrit **après** `data` ;
//! - `data` : un compteur d'éditions sur 4 octets, puis les paquets, contigus.
//!
//! Le PCM est confié au décodeur PCM ; les codecs compressés deviennent une piste de paquets
//! lue par le décodeur MPEG-4, dont ils partagent les décodeurs de paquets.

use crate::decoder::ac3::ac3_config_from_frame;
use crate::decoder::flac::parse_frame_header;
use crate::decoder::{invalid_data, unsupported};
use crate::source::codec::AudioCodec;
use crate::source::codec::flac::STREAM_INFO_LEN;
use crate::source::codec::pcm::{PcmEncoding, PcmLayout};
use crate::source::format::mpeg4::{Mpeg4Codec, Mpeg4Smpb, Mpeg4Track, SampleTable, read_esds};
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::{self, Read, Seek, SeekFrom};

const FILE_HEADER_LEN: u64 = 8;
const CHUNK_HEADER_LEN: u64 = 12;
const DESC_LEN: usize = 32;
const MAX_CHUNKS: usize = 4096;
/// Bornes des chunks chargés en mémoire.
const MAX_KUKI: u64 = 1 << 20;
const MAX_PAKT: u64 = 256 << 20;

/// Drapeaux de `lpcm`.
const FLAG_FLOAT: u32 = 1;
const FLAG_LITTLE_ENDIAN: u32 = 2;

// Appelé après reconnaissance de `caff` par le détecteur commun.
pub(crate) fn detect_caf_format(header: &[u8]) -> AudioFormatResult {
    if header.len() < 8 {
        return AudioFormatResult::NeedMoreData { minimum_len: 8 };
    }
    // Seule la version 1 existe ; le champ de drapeaux est réservé.
    if u16::from_be_bytes([header[4], header[5]]) != 1 {
        return AudioFormatResult::Unknown;
    }
    AudioFormatResult::Detected(AudioFileFormat::Caf)
}

/// Contenu du chunk `desc`.
#[derive(Debug, Clone, Copy)]
struct Description {
    sample_rate: f64,
    format: [u8; 4],
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    channels: u32,
    bits_per_channel: u32,
}

impl Description {
    fn parse(bytes: &[u8; DESC_LEN]) -> Self {
        let u32_at = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        Self {
            sample_rate: f64::from_be_bytes(bytes[..8].try_into().unwrap()),
            format: bytes[8..12].try_into().unwrap(),
            flags: u32_at(12),
            bytes_per_packet: u32_at(16),
            frames_per_packet: u32_at(20),
            channels: u32_at(24),
            bits_per_channel: u32_at(28),
        }
    }

    fn codec(&self) -> AudioCodec {
        match &self.format {
            b"lpcm" => AudioCodec::Pcm,
            b"alaw" => AudioCodec::G711Alaw,
            b"ulaw" => AudioCodec::G711Mulaw,
            b"alac" => AudioCodec::Alac,
            b"aac " => AudioCodec::Aac,
            b"flac" => AudioCodec::Flac,
            b"opus" => AudioCodec::Opus,
            b"ac-3" => AudioCodec::Ac3,
            b"ec-3" => AudioCodec::Eac3,
            b".mp1" => AudioCodec::Mp1,
            b".mp2" => AudioCodec::Mp2,
            b".mp3" => AudioCodec::Mp3,
            _ => AudioCodec::Unknown,
        }
    }

    /// Fréquence entière (une fréquence fractionnaire ou nulle est refusée).
    fn integer_rate(&self) -> io::Result<u32> {
        let rate = self.sample_rate;
        if rate.fract() != 0.0 || !(1.0..=f64::from(u32::MAX)).contains(&rate) {
            return Err(invalid_data("Fréquence CAF invalide"));
        }
        Ok(rate as u32)
    }

    fn channel_count(&self) -> io::Result<u16> {
        u16::try_from(self.channels)
            .ok()
            .filter(|&channels| channels > 0)
            .ok_or_else(|| invalid_data("Nombre de canaux CAF invalide"))
    }
}

/// Position et longueur d'un contenu dans le fichier.
#[derive(Debug, Clone, Copy)]
struct Range {
    offset: u64,
    len: u64,
}

#[derive(Debug)]
struct CafFile {
    desc: Description,
    kuki: Option<Vec<u8>>,
    pakt: Option<Range>,
    /// Paquets, après le compteur d'éditions.
    data: Option<Range>,
}

fn read_chunks(source: &mut (impl Read + Seek), start: u64) -> io::Result<CafFile> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(start))?;
    let mut header = [0u8; FILE_HEADER_LEN as usize];
    source.read_exact(&mut header)?;
    if &header[..4] != b"caff" {
        return Err(invalid_data("En-tête CAF absent"));
    }
    let (mut desc, mut kuki, mut pakt, mut data) = (None, None, None, None);
    let mut position = start + FILE_HEADER_LEN;
    for _ in 0..MAX_CHUNKS {
        if position.saturating_add(CHUNK_HEADER_LEN) > file_len {
            break;
        }
        source.seek(SeekFrom::Start(position))?;
        let mut chunk = [0u8; CHUNK_HEADER_LEN as usize];
        source.read_exact(&mut chunk)?;
        let size = i64::from_be_bytes(chunk[4..12].try_into().unwrap());
        let content = position + CHUNK_HEADER_LEN;
        let available = file_len - content;
        // Taille −1 : chunk data final de longueur inconnue (enregistrement en continu).
        let len = match size {
            -1 if &chunk[..4] == b"data" => available,
            size if size >= 0 => (size as u64).min(available),
            _ => return Err(invalid_data("Taille de chunk CAF invalide")),
        };
        match &chunk[..4] {
            b"desc" if desc.is_none() => {
                let mut bytes = [0u8; DESC_LEN];
                if len < DESC_LEN as u64 {
                    return Err(invalid_data("Chunk desc CAF tronqué"));
                }
                source.read_exact(&mut bytes)?;
                desc = Some(Description::parse(&bytes));
            }
            b"kuki" if kuki.is_none() && len <= MAX_KUKI => {
                let mut bytes = vec![0; len as usize];
                source.read_exact(&mut bytes)?;
                kuki = Some(bytes);
            }
            b"pakt" if pakt.is_none() => pakt = Some(Range { offset: content, len }),
            b"data" if data.is_none() => {
                // Compteur d'éditions, sans usage pour la lecture.
                let len = len.checked_sub(4).ok_or_else(|| invalid_data("Chunk data CAF tronqué"))?;
                data = Some(Range { offset: content + 4, len });
            }
            _ => {}
        }
        if size == -1 {
            break;
        }
        position = content.saturating_add(size as u64);
    }
    let desc = desc.ok_or_else(|| invalid_data("Chunk desc CAF absent"))?;
    Ok(CafFile { desc, kuki, pakt, data })
}

/// Codec annoncé par `desc`, sans lire de paquet.
pub(crate) fn read_caf_codec(source: &mut (impl Read + Seek), start: u64) -> io::Result<AudioCodec> {
    Ok(read_chunks(source, start)?.desc.codec())
}

/// Description des échantillons PCM (`lpcm`, `alaw`, `ulaw`) pour le décodeur PCM.
pub(crate) fn read_caf_layout(source: &mut (impl Read + Seek)) -> io::Result<PcmLayout> {
    let file = read_chunks(source, 0)?;
    let desc = file.desc;
    let data = file.data.ok_or_else(|| invalid_data("Chunk data CAF absent"))?;
    let channels = desc.channel_count()?;
    // Une trame par paquet ; le conteneur d'un échantillon se déduit de la taille de trame.
    if desc.frames_per_packet != 1 || desc.bytes_per_packet % u32::from(channels) != 0 {
        return Err(invalid_data("Paramètres PCM CAF incohérents"));
    }
    let bytes = desc.bytes_per_packet / u32::from(channels);
    let little_endian = desc.flags & FLAG_LITTLE_ENDIAN != 0;
    let encoding = match (&desc.format, bytes) {
        (b"lpcm", 4 | 8) if desc.flags & FLAG_FLOAT != 0 => PcmEncoding::Float { bytes: bytes as u8, little_endian },
        // L'entier 8 bits est signé, comme en AIFF.
        (b"lpcm", 1..=4) if desc.flags & FLAG_FLOAT == 0 => {
            PcmEncoding::Int { bytes: bytes as u8, little_endian, unsigned: false }
        }
        (b"alaw", 1) => PcmEncoding::Alaw,
        (b"ulaw", 1) => PcmEncoding::Mulaw,
        _ => return Err(unsupported("Codage PCM CAF non pris en charge")),
    };
    let frame_len = u64::from(desc.bytes_per_packet);
    Ok(PcmLayout {
        sample_rate: desc.integer_rate()?,
        channels,
        encoding,
        data_offset: data.offset,
        data_len: data.len - data.len % frame_len,
    })
}

/// Entier de la table des paquets : 7 bits par octet, poids forts d'abord, bit 7 = suite.
fn read_varint(bytes: &[u8], position: &mut usize) -> io::Result<u64> {
    let mut value = 0u64;
    for _ in 0..10 {
        let byte = *bytes.get(*position).ok_or_else(|| invalid_data("Table pakt CAF tronquée"))?;
        *position += 1;
        value = (value << 7) | u64::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid_data("Entier de la table pakt CAF trop long"))
}

/// Paquets (taille, durée) et fenêtre sans blanc de la table `pakt`, ou paquets constants.
fn read_packets(
    source: &mut (impl Read + Seek),
    file: &CafFile,
    data: Range,
) -> io::Result<(Vec<(u32, u32)>, Option<Mpeg4Smpb>)> {
    let desc = file.desc;
    let (constant_size, constant_frames) = (desc.bytes_per_packet, desc.frames_per_packet);
    let Some(pakt) = file.pakt else {
        if constant_size == 0 || constant_frames == 0 {
            return Err(invalid_data("Table pakt CAF absente"));
        }
        let count = data.len / u64::from(constant_size);
        let count = usize::try_from(count.min(u64::from(u32::MAX))).unwrap_or(0);
        return Ok((vec![(constant_size, constant_frames); count], None));
    };
    if pakt.len > MAX_PAKT || pakt.len < 24 {
        return Err(invalid_data("Table pakt CAF de taille invalide"));
    }
    source.seek(SeekFrom::Start(pakt.offset))?;
    let mut bytes = vec![0; pakt.len as usize];
    source.read_exact(&mut bytes)?;
    let count = i64::from_be_bytes(bytes[..8].try_into().unwrap());
    let valid = i64::from_be_bytes(bytes[8..16].try_into().unwrap());
    let priming = i32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let remainder = i32::from_be_bytes(bytes[20..24].try_into().unwrap());
    // Chaque entrée prend au moins un octet : le nombre annoncé est borné par la table.
    let entries = u64::from(constant_size == 0) + u64::from(constant_frames == 0);
    let count = u64::try_from(count).map_err(|_| invalid_data("Nombre de paquets CAF négatif"))?;
    let count = if entries == 0 { count } else { count.min((pakt.len - 24) / entries) };
    let count = count.min(data.len).min(u64::from(u32::MAX)) as usize;

    let mut packets = Vec::with_capacity(count);
    let mut position = 24;
    let mut used = 0u64;
    for _ in 0..count {
        let size = match constant_size {
            0 => read_varint(&bytes, &mut position)?,
            size => u64::from(size),
        };
        let frames = match constant_frames {
            0 => read_varint(&bytes, &mut position)?,
            frames => u64::from(frames),
        };
        let (Ok(size), Ok(frames)) = (u32::try_from(size), u32::try_from(frames)) else {
            return Err(invalid_data("Paquet CAF trop grand"));
        };
        // Fichier tronqué : les paquets incomplets ne sont pas annoncés.
        used += u64::from(size);
        if used > data.len {
            break;
        }
        packets.push((size, frames));
    }
    let smpb = Mpeg4Smpb {
        delay: u64::try_from(priming).unwrap_or(0),
        padding: u64::try_from(remainder).unwrap_or(0),
        length: u64::try_from(valid).unwrap_or(0),
    };
    Ok((packets, Some(smpb)))
}

/// STREAMINFO FLAC : celui du cookie s'il existe (`fLaC` ou FLACSpecificBox), sinon
/// reconstitué d'après `desc` et l'en-tête de la première trame (FFmpeg n'écrit pas de cookie).
fn flac_stream_info(
    kuki: Option<&[u8]>,
    desc: &Description,
    first_packet: &[u8],
    packets: &[(u32, u32)],
    total: u64,
) -> io::Result<Vec<u8>> {
    if let Some(mut cookie) = kuki {
        if cookie.starts_with(b"fLaC") || cookie.starts_with(&[0, 0, 0, 0]) {
            cookie = &cookie[4..];
        }
        // En-tête du bloc STREAMINFO : type 0, longueur 34.
        if cookie.len() >= 4 + STREAM_INFO_LEN && cookie[0] & 0x7F == 0 {
            return Ok(cookie[4..4 + STREAM_INFO_LEN].to_vec());
        }
    }
    let header = parse_frame_header(first_packet)?;
    let bits = header
        .bits_per_sample
        .map(u32::from)
        .or((desc.bits_per_channel > 0).then_some(desc.bits_per_channel))
        .ok_or_else(|| invalid_data("Profondeur FLAC inconnue dans le CAF"))?;
    let rate = desc.integer_rate()?;
    let channels = u64::from(desc.channel_count()?);
    let max_block = packets.iter().map(|&(_, frames)| frames).max().unwrap_or(4096).clamp(16, 65_535);
    // Blocs min/max (16 bits), trames min/max inconnues (24 bits), puis 64 bits de
    // fréquence, canaux, profondeur et durée, et un MD5 nul (absent).
    let mut info = Vec::with_capacity(STREAM_INFO_LEN);
    info.extend(16u16.to_be_bytes());
    info.extend((max_block as u16).to_be_bytes());
    info.extend([0; 6]);
    let packed = (u64::from(rate) << 44) | ((channels - 1) << 41) | (u64::from(bits - 1) << 36) | (total & 0xF_FFFF_FFFF);
    info.extend(packed.to_be_bytes());
    info.extend([0; 16]);
    Ok(info)
}

/// Piste de paquets d'un CAF compressé, pour le décodeur MPEG-4.
pub(crate) fn read_caf_track(source: &mut (impl Read + Seek)) -> io::Result<Mpeg4Track> {
    let file = read_chunks(source, 0)?;
    let desc = file.desc;
    let data = file.data.ok_or_else(|| invalid_data("Chunk data CAF absent"))?;
    let (packets, smpb) = read_packets(source, &file, data)?;
    let first_len = packets.first().map_or(0, |&(size, _)| size).min(64);
    let mut first = vec![0; first_len as usize];
    source.seek(SeekFrom::Start(data.offset))?;
    source.read_exact(&mut first)?;

    let codec = match &desc.format {
        b"alac" => Mpeg4Codec::Alac {
            cookie: file.kuki.clone().ok_or_else(|| invalid_data("Cookie ALAC absent du CAF"))?,
        },
        b"aac " => {
            let kuki = file.kuki.as_deref().ok_or_else(|| invalid_data("Descripteur AAC absent du CAF"))?;
            // Le cookie est un ES_Descriptor (tag 3) ; certains outils gardent l'en-tête de
            // la box esds (version et drapeaux).
            let esds = if kuki.first() == Some(&3) { [&[0; 4][..], kuki].concat() } else { kuki.to_vec() };
            let (_, config) = read_esds(&esds)?.ok_or_else(|| invalid_data("Descripteur AAC du CAF invalide"))?;
            Mpeg4Codec::Aac { audio_specific_config: config.to_vec() }
        }
        b"flac" => {
            let total = smpb.map_or(0, |smpb| smpb.length);
            Mpeg4Codec::Flac { stream_info: flac_stream_info(file.kuki.as_deref(), &desc, &first, &packets, total)? }
        }
        b"ac-3" | b"ec-3" => {
            let (eac3, config) = ac3_config_from_frame(&first).ok_or_else(|| invalid_data("Trame AC-3 initiale invalide"))?;
            Mpeg4Codec::Ac3 { eac3, config }
        }
        b".mp1" | b".mp2" | b".mp3" => {
            let first_header = first.get(..4).and_then(|bytes| bytes.try_into().ok());
            Mpeg4Codec::MpegAudio { first_header: first_header.ok_or_else(|| invalid_data("Trame MPEG initiale absente"))? }
        }
        _ => return Err(unsupported("Codec CAF non pris en charge")),
    };
    let sample_rate = desc.integer_rate()?;
    let mut table = SampleTable::empty();
    table.append_run(data.offset, &packets);
    Ok(Mpeg4Track {
        id: 1,
        codec,
        timescale: sample_rate,
        sample_rate,
        channels: desc.channel_count()?,
        edit: None,
        smpb,
        table,
        fragments: None,
    })
}

#[cfg(test)]
#[path = "caf_reader_tests.rs"]
mod tests;
