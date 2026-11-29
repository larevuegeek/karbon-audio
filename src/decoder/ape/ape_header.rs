//! En-tête Monkey's Audio : descripteur et en-tête séparés (≥ 3.98) ou en-tête ancien
//! (3.80–3.97), table des positions des trames et, avant 3.81, table des bits de départ.
//! Les positions de la table sont relatives au mot « MAC » : un tag ID3v2 initial est sauté.
//! Disposition : documentation du format Monkey's Audio (structures APE_DESCRIPTOR,
//! APE_HEADER et APE_HEADER_OLD), vérifiée sur les fichiers de la suite FATE de FFmpeg.

use crate::decoder::{invalid_data, unsupported};
use crate::tags::id3_detector::skip_id3_tag;
use std::io::{self, Read, Seek, SeekFrom};

/// Plus ancienne version décodée : les fichiers antérieurs utilisent un autre codage.
const MIN_VERSION: u16 = 3800;
/// Version la plus récente connue (Monkey's Audio 3.99 et suivants l'écrivent encore).
const MAX_VERSION: u16 = 3990;

// Drapeaux de l'en-tête ancien.
const FLAG_8_BIT: u16 = 1;
const FLAG_CRC: u16 = 2;
const FLAG_PEAK_LEVEL: u16 = 4;
const FLAG_24_BIT: u16 = 8;
const FLAG_SEEK_ELEMENTS: u16 = 16;
const FLAG_CREATE_WAV_HEADER: u16 = 32;

/// Empreinte MD5 du fichier (≥ 3.98) : elle couvre les octets compressés de `start` à `end`
/// (en-tête WAV, trames, données de fin), puis l'en-tête APE de 24 octets et la table des
/// positions (ordre constaté sur les fichiers de référence).
#[derive(Debug, Clone)]
pub(crate) struct ApeFileMd5 {
    pub start: u64,
    pub end: u64,
    pub header: [u8; 24],
    pub seek_table: Vec<u8>,
    pub digest: [u8; 16],
}

#[derive(Debug, Clone)]
pub(crate) struct ApeHeader {
    pub version: u16,
    pub compression: u16,
    pub channels: u16,
    pub bits: u16,
    pub sample_rate: u32,
    pub blocks_per_frame: u32,
    pub final_frame_blocks: u32,
    pub total_frames: u32,
    /// Position de chaque trame dans le fichier (premier octet utile).
    pub frame_offsets: Vec<u64>,
    /// Bits à sauter en plus au début de chaque trame (versions < 3.81 seulement).
    pub frame_bits: Vec<u8>,
    /// Fin des données utiles de la dernière trame.
    pub data_end: u64,
    pub file_len: u64,
    pub md5: Option<ApeFileMd5>,
}

impl ApeHeader {
    pub(crate) fn total_samples(&self) -> u64 {
        u64::from(self.total_frames - 1) * u64::from(self.blocks_per_frame)
            + u64::from(self.final_frame_blocks)
    }

    pub(crate) fn frame_blocks(&self, frame: usize) -> u32 {
        if frame + 1 == self.total_frames as usize {
            self.final_frame_blocks
        } else {
            self.blocks_per_frame
        }
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_at<R: Read + Seek>(source: &mut R, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
    source.seek(SeekFrom::Start(offset))?;
    source.read_exact(buffer).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => invalid_data("En-tête APE tronqué"),
        _ => error,
    })
}

/// Lit une table de `count` entiers de 32 bits, bornée par la taille du fichier.
fn read_table<R: Read + Seek>(source: &mut R, offset: u64, count: u64, file_len: u64) -> io::Result<Vec<u32>> {
    if offset.saturating_add(count * 4) > file_len {
        return Err(invalid_data("Table des trames APE hors du fichier"));
    }
    let mut bytes = vec![0; count as usize * 4];
    read_at(source, offset, &mut bytes)?;
    Ok(bytes.as_chunks::<4>().0.iter().map(|&word| u32::from_le_bytes(word)).collect())
}

pub(crate) fn read_ape_header<R: Read + Seek>(source: &mut R) -> io::Result<ApeHeader> {
    let file_len = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let mut probe = Vec::with_capacity(16);
    (&mut *source).take(16).read_to_end(&mut probe)?;
    skip_id3_tag(source, &mut probe)?;
    let junk = source.stream_position()? - probe.len() as u64;
    if !probe.starts_with(b"MAC ") {
        return Err(invalid_data("Signature Monkey's Audio absente"));
    }
    if probe.len() < 6 {
        return Err(invalid_data("En-tête APE tronqué"));
    }
    let version = u16_at(&probe, 4);
    if version < MIN_VERSION {
        return Err(unsupported("Version Monkey's Audio antérieure à 3.80 non prise en charge"));
    }
    if version > MAX_VERSION {
        return Err(unsupported("Version Monkey's Audio inconnue"));
    }
    let mut header = if version >= 3980 {
        read_current_header(source, junk, version, file_len)?
    } else {
        read_old_header(source, junk, version, file_len)?
    };
    header.file_len = file_len;
    validate(&header)?;
    Ok(header)
}

fn read_current_header<R: Read + Seek>(
    source: &mut R,
    junk: u64,
    version: u16,
    file_len: u64,
) -> io::Result<ApeHeader> {
    let mut descriptor = [0; 52];
    read_at(source, junk, &mut descriptor)?;
    let descriptor_bytes = u64::from(u32_at(&descriptor, 8));
    let header_bytes = u64::from(u32_at(&descriptor, 12));
    let seek_table_bytes = u64::from(u32_at(&descriptor, 16));
    let header_data_bytes = u64::from(u32_at(&descriptor, 20));
    let frame_data_bytes = u64::from(u32_at(&descriptor, 24)) | (u64::from(u32_at(&descriptor, 28)) << 32);
    let terminating_bytes = u64::from(u32_at(&descriptor, 32));
    if descriptor_bytes < 52 || header_bytes < 24 {
        return Err(invalid_data("Descripteur APE incohérent"));
    }
    let mut fields = [0; 24];
    read_at(source, junk + descriptor_bytes, &mut fields)?;
    let total_frames = u32_at(&fields, 12);
    let table_offset = junk + descriptor_bytes + header_bytes;
    let entries = (seek_table_bytes / 4).min(u64::from(total_frames));
    let seek_table = read_table(source, table_offset, entries, file_len)?;
    let md5_start = table_offset + seek_table_bytes;
    let data_end = md5_start + header_data_bytes + frame_data_bytes;
    let digest: [u8; 16] = descriptor[36..52].try_into().unwrap();
    let mut md5 = None;
    if digest != [0; 16] && md5_start <= file_len {
        let mut seek_table = vec![0; seek_table_bytes as usize];
        read_at(source, table_offset, &mut seek_table)?;
        md5 = Some(ApeFileMd5 {
            start: md5_start,
            end: data_end.saturating_add(terminating_bytes),
            header: fields,
            seek_table,
            digest,
        });
    }
    Ok(ApeHeader {
        version,
        compression: u16_at(&fields, 0),
        blocks_per_frame: u32_at(&fields, 4),
        final_frame_blocks: u32_at(&fields, 8),
        total_frames,
        bits: u16_at(&fields, 16),
        channels: u16_at(&fields, 18),
        sample_rate: u32_at(&fields, 20),
        frame_offsets: absolute_offsets(&seek_table, junk, file_len),
        frame_bits: Vec::new(),
        data_end,
        file_len,
        md5,
    })
}

fn read_old_header<R: Read + Seek>(
    source: &mut R,
    junk: u64,
    version: u16,
    file_len: u64,
) -> io::Result<ApeHeader> {
    let mut fields = [0; 32];
    read_at(source, junk, &mut fields)?;
    let compression = u16_at(&fields, 6);
    let flags = u16_at(&fields, 8);
    let wav_header_bytes = u64::from(u32_at(&fields, 16));
    let terminating_bytes = u64::from(u32_at(&fields, 20));
    let total_frames = u32_at(&fields, 24);
    if flags & FLAG_CRC == 0 {
        return Err(unsupported("Trames APE sans CRC (encodeur antérieur à 3.80) non prises en charge"));
    }
    let mut position = junk + 32;
    if flags & FLAG_PEAK_LEVEL != 0 {
        position += 4;
    }
    let seek_entries = if flags & FLAG_SEEK_ELEMENTS != 0 {
        let mut count = [0; 4];
        read_at(source, position, &mut count)?;
        position += 4;
        u64::from(u32::from_le_bytes(count))
    } else {
        u64::from(total_frames)
    };
    if flags & FLAG_CREATE_WAV_HEADER == 0 {
        position += wav_header_bytes;
    }
    let entries = seek_entries.min(u64::from(total_frames));
    let seek_table = read_table(source, position, entries, file_len)?;
    position += seek_entries * 4;
    let mut frame_bits = Vec::new();
    if version < 3810 && seek_table.len() == total_frames as usize {
        frame_bits = vec![0; total_frames as usize];
        read_at(source, position, &mut frame_bits)?;
    }
    let bits = if flags & FLAG_8_BIT != 0 {
        8
    } else if flags & FLAG_24_BIT != 0 {
        24
    } else {
        16
    };
    let blocks_per_frame = if version >= 3950 {
        73728 * 4
    } else if version >= 3900 || compression >= 4000 {
        73728
    } else {
        9216
    };
    Ok(ApeHeader {
        version,
        compression,
        channels: u16_at(&fields, 10),
        bits,
        sample_rate: u32_at(&fields, 12),
        blocks_per_frame,
        final_frame_blocks: u32_at(&fields, 28),
        total_frames,
        frame_offsets: absolute_offsets(&seek_table, junk, file_len),
        frame_bits,
        data_end: file_len.saturating_sub(terminating_bytes),
        file_len,
        md5: None,
    })
}

/// Positions absolues ; au-delà de 4 Gio, une valeur qui recule signale un débordement
/// de la table sur 32 bits plutôt qu'une incohérence.
fn absolute_offsets(table: &[u32], junk: u64, file_len: u64) -> Vec<u64> {
    let mut high = 0u64;
    let mut previous = 0u32;
    table
        .iter()
        .map(|&entry| {
            if entry < previous && file_len > u64::from(u32::MAX) {
                high += 1 << 32;
            }
            previous = entry;
            junk + high + u64::from(entry)
        })
        .collect()
}

fn validate(header: &ApeHeader) -> io::Result<()> {
    if !(1..=2).contains(&header.channels) {
        return Err(unsupported("Nombre de canaux APE non pris en charge"));
    }
    if !matches!(header.bits, 8 | 16 | 24 | 32) {
        return Err(unsupported("Résolution APE non prise en charge"));
    }
    if header.sample_rate == 0 {
        return Err(invalid_data("Fréquence d'échantillonnage APE nulle"));
    }
    if header.compression == 0 || !header.compression.is_multiple_of(1000) || header.compression > 5000 {
        return Err(invalid_data("Niveau de compression APE inconnu"));
    }
    if header.total_frames == 0 {
        return Err(invalid_data("Aucune trame APE"));
    }
    if header.blocks_per_frame == 0
        || header.final_frame_blocks == 0
        || header.final_frame_blocks > header.blocks_per_frame
    {
        return Err(invalid_data("Taille de trame APE incohérente"));
    }
    if header.frame_offsets.len() < header.total_frames as usize {
        return Err(invalid_data("Table des trames APE plus courte que le nombre de trames"));
    }
    if header.frame_offsets[0] >= header.file_len {
        return Err(invalid_data("Première trame APE hors du fichier"));
    }
    Ok(())
}
