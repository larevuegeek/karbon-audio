//! En-tête ASF : propriétés du fichier, flux audio (WAVEFORMATEX, étalement d'erreurs) et
//! position des paquets. Parcours par seek : pochettes et métadonnées ne sont jamais chargées.

// Sans la feature `wma`, seule la sonde utilise ce module (le lecteur de paquets est retiré).
#![cfg_attr(not(feature = "wma"), allow(dead_code))]

use super::asf_object::*;
use crate::source::codec::AudioCodec;
use std::io::{self, Read, Seek, SeekFrom};

/// Budget de lecture de la sonde : quelques objets, jamais les métadonnées.
const PROBE_BUDGET: usize = 64 * 1024;
/// Budget de l'ouverture d'un décodeur.
const OPEN_BUDGET: usize = 8 * 1024 * 1024;
/// Plus grand objet de propriétés chargé.
const MAX_PROPERTIES: usize = 64 * 1024;
/// Plus grand paquet ASF accepté.
const MAX_PACKET_SIZE: u32 = 1 << 20;

/// Étalement des erreurs audio : l'objet est entrelacé par blocs de `chunk_size` octets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AsfSpread {
    pub span: u8,
    pub packet_size: u16,
    pub chunk_size: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AsfAudioStream {
    pub number: u8,
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bytes_per_second: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    /// Octets propres au codec, après le WAVEFORMATEX.
    pub extra: Vec<u8>,
    pub spread: Option<AsfSpread>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AsfHeader {
    pub packet_size: u32,
    /// Durée de lecture (100 ns), préchargement compris.
    pub play_duration: u64,
    /// Préchargement en millisecondes, retiré des horodatages.
    pub preroll: u64,
    pub audio: AsfAudioStream,
    /// Premier paquet et fin des paquets.
    pub data_start: u64,
    pub data_end: u64,
}

/// Codec WMA d'un format WAVEFORMATEX : v1, v2, Pro, Lossless et Voice.
pub(crate) fn is_wma_tag(tag: u16) -> bool {
    matches!(tag, 0x0160..=0x0163 | 0x000A)
}

/// Identification bornée du codec du premier flux audio (sonde).
pub(crate) fn read_asf_codec(
    source: &mut (impl Read + Seek),
    start: u64,
) -> io::Result<AudioCodec> {
    let mut reader = ObjectReader {
        source,
        remaining: PROBE_BUDGET,
    };
    match scan_header(&mut reader, start) {
        Ok(Some(scan)) => Ok(match scan.audio {
            Some(audio) if is_wma_tag(audio.format_tag) => AudioCodec::Wma,
            _ => AudioCodec::Unknown,
        }),
        Ok(None) => Ok(AudioCodec::Unknown),
        // Structure abîmée ou tronquée : le conteneur reste reconnu, le codec inconnu.
        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => {
            Ok(AudioCodec::Unknown)
        }
        Err(error) => Err(error),
    }
}

/// En-tête complet pour la lecture : le premier flux audio est retenu.
pub(crate) fn read_asf_header(source: &mut (impl Read + Seek)) -> io::Result<AsfHeader> {
    let file_end = source.seek(SeekFrom::End(0))?;
    let mut reader = ObjectReader {
        source,
        remaining: OPEN_BUDGET,
    };
    let scan = scan_header(&mut reader, 0)?.ok_or_else(|| invalid("En-tête ASF illisible"))?;
    let audio = scan.audio.ok_or_else(|| invalid("Aucun flux audio ASF"))?;
    let (packet_size, play_duration, preroll) =
        scan.file.ok_or_else(|| invalid("Propriétés du fichier ASF absentes"))?;
    if packet_size == 0 || packet_size > MAX_PACKET_SIZE {
        return Err(invalid("Taille de paquet ASF invalide"));
    }
    // L'objet de données suit l'en-tête ; sa taille peut être nulle (diffusion).
    let mut data = [0; 50];
    if file_end < scan.header_end + 50 || !reader.read_at(scan.header_end, &mut data)? {
        return Err(invalid("Objet de données ASF absent"));
    }
    if data[..16] != DATA_OBJECT {
        return Err(invalid("Objet de données ASF absent"));
    }
    let size = u64::from_le_bytes(data[16..24].try_into().unwrap());
    let data_start = scan.header_end + 50;
    let data_end = match scan.header_end.checked_add(size) {
        Some(end) if size >= 50 && end <= file_end => end,
        _ => file_end,
    };
    Ok(AsfHeader {
        packet_size,
        play_duration,
        preroll,
        audio,
        data_start,
        data_end,
    })
}

struct HeaderScan {
    header_end: u64,
    /// Taille des paquets, durée de lecture, préchargement.
    file: Option<(u32, u64, u64)>,
    audio: Option<AsfAudioStream>,
}

fn scan_header<S: Read + Seek>(
    reader: &mut ObjectReader<'_, S>,
    start: u64,
) -> io::Result<Option<HeaderScan>> {
    let mut first = [0; 30];
    if !reader.read_at(start, &mut first)? || first[..16] != HEADER_OBJECT {
        return Ok(None);
    }
    let size = u64::from_le_bytes(first[16..24].try_into().unwrap());
    let header_end = start
        .checked_add(size)
        .filter(|_| size >= 30)
        .ok_or_else(|| invalid("Taille d'en-tête ASF invalide"))?;
    let mut scan = HeaderScan {
        header_end,
        file: None,
        audio: None,
    };
    let mut position = start + 30;
    while let Some(object) = reader.object_at(position, header_end)? {
        position = object.end;
        if object.guid == FILE_PROPERTIES {
            let Some(content) = reader.content(&object, MAX_PROPERTIES)? else {
                return Ok(None);
            };
            scan.file = parse_file_properties(&content);
        } else if object.guid == STREAM_PROPERTIES && scan.audio.is_none() {
            let Some(content) = reader.content(&object, MAX_PROPERTIES)? else {
                return Ok(None);
            };
            scan.audio = parse_stream_properties(&content);
        } else if object.guid == HEADER_EXTENSION && scan.audio.is_none() {
            scan.audio = scan_extension(reader, &object)?;
        }
        if scan.file.is_some() && scan.audio.is_some() {
            break;
        }
    }
    Ok(Some(scan))
}

fn parse_file_properties(content: &[u8]) -> Option<(u32, u64, u64)> {
    let mut cursor = LeCursor::new(content);
    cursor.bytes(16 + 8 + 8 + 8)?; // Identifiant, taille, date, nombre de paquets.
    let play_duration = cursor.u64()?;
    cursor.u64()?; // Durée d'envoi.
    let preroll = cursor.u64()?;
    cursor.u32()?; // Drapeaux.
    let _min_packet = cursor.u32()?;
    let max_packet = cursor.u32()?;
    Some((max_packet, play_duration, preroll))
}

/// Flux audio d'un objet Stream Properties (contenu sans l'en-tête d'objet).
fn parse_stream_properties(content: &[u8]) -> Option<AsfAudioStream> {
    let mut cursor = LeCursor::new(content);
    let kind = cursor.guid()?;
    let correction = cursor.guid()?;
    cursor.u64()?; // Décalage temporel.
    let type_len = cursor.u32()? as usize;
    let correction_len = cursor.u32()? as usize;
    let flags = cursor.u16()?;
    cursor.u32()?;
    let format = cursor.bytes(type_len)?;
    let correction_data = cursor.bytes(correction_len)?;
    if kind != AUDIO_MEDIA {
        return None;
    }
    let mut wave = LeCursor::new(format);
    let mut stream = AsfAudioStream {
        number: (flags & 0x7F) as u8,
        format_tag: wave.u16()?,
        channels: wave.u16()?,
        sample_rate: wave.u32()?,
        bytes_per_second: wave.u32()?,
        block_align: wave.u16()?,
        bits_per_sample: wave.u16()?,
        extra: Vec::new(),
        spread: None,
    };
    if let Some(extra_len) = wave.u16() {
        let extra = wave.bytes(usize::from(extra_len).min(wave.remaining()))?;
        stream.extra = extra.to_vec();
        // WAVE_FORMAT_EXTENSIBLE : le vrai format est en tête du sous-format.
        if stream.format_tag == 0xFFFE && extra.len() >= 22 {
            stream.format_tag = u16::from_le_bytes([extra[6], extra[7]]);
            stream.extra = extra[22..].to_vec();
        }
    }
    if correction == AUDIO_SPREAD {
        let mut spread = LeCursor::new(correction_data);
        if let (Some(span), Some(packet_size), Some(chunk_size)) =
            (spread.u8(), spread.u16(), spread.u16())
        {
            let valid = span > 1
                && chunk_size > 0
                && packet_size % chunk_size == 0
                && packet_size / chunk_size > 1;
            stream.spread = valid.then_some(AsfSpread {
                span,
                packet_size,
                chunk_size,
            });
        }
    }
    Some(stream)
}

/// Flux audio décrit dans une extension d'en-tête (Extended Stream Properties).
fn scan_extension<S: Read + Seek>(
    reader: &mut ObjectReader<'_, S>,
    extension: &ObjectHeader,
) -> io::Result<Option<AsfAudioStream>> {
    let mut prefix = [0; 22];
    if extension.end - extension.content < 22 || !reader.read_at(extension.content, &mut prefix)? {
        return Ok(None);
    }
    let size = u64::from(u32::from_le_bytes(prefix[18..22].try_into().unwrap()));
    let end = (extension.content + 22).saturating_add(size).min(extension.end);
    let mut position = extension.content + 22;
    while let Some(object) = reader.object_at(position, end)? {
        position = object.end;
        if object.guid != EXTENDED_STREAM_PROPERTIES {
            continue;
        }
        let Some(content) = reader.content(&object, MAX_PROPERTIES)? else {
            return Ok(None);
        };
        if let Some(audio) = embedded_stream(&content) {
            return Ok(Some(audio));
        }
    }
    Ok(None)
}

fn embedded_stream(content: &[u8]) -> Option<AsfAudioStream> {
    let mut cursor = LeCursor::new(content);
    cursor.bytes(60)?;
    let names = cursor.u16()?;
    let systems = cursor.u16()?;
    for _ in 0..names {
        cursor.u16()?;
        let length = usize::from(cursor.u16()?);
        cursor.bytes(length)?;
    }
    for _ in 0..systems {
        cursor.bytes(18)?;
        let length = cursor.u32()? as usize;
        cursor.bytes(length)?;
    }
    if cursor.guid()? != STREAM_PROPERTIES {
        return None;
    }
    let size = usize::try_from(cursor.u64()?).ok()?;
    parse_stream_properties(cursor.bytes(size.checked_sub(24)?)?)
}
