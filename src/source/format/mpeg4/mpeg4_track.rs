//! Description de la piste audio lue dans `moov` : codec, échelle de temps, tables,
//! liste d'éditions et données iTunes de lecture sans blanc (iTunSMPB).
//!
//! Choix de la piste comme `default_track` de Symphonia : la première dont la description
//! d'échantillons désigne un codec audio connu, quel que soit le gestionnaire (hdlr).

use super::mpeg4_box::{FieldReader, boxes, child, descendant};
use super::mpeg4_sample_table::SampleTable;
use crate::decoder::{invalid_data, unsupported};
use std::io;

/// Échantillons d'un trun sans champs individuels : borne contre les tailles absurdes.
const MAX_RUN_WITHOUT_FIELDS: u64 = 1 << 20;

/// Configuration nécessaire au décodeur du codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mpeg4Codec {
    /// Cookie ALAC (ALACSpecificConfig, 24 ou 48 octets).
    Alac { cookie: Vec<u8> },
    /// AudioSpecificConfig MPEG-4 (descripteur DecoderSpecificInfo de esds).
    Aac { audio_specific_config: Vec<u8> },
    /// STREAMINFO FLAC (34 octets) de la box dfLa.
    Flac { stream_info: Vec<u8> },
    /// AC-3 (`ac-3`) ou E-AC-3 (`ec-3`) : contenu de la box `dac3` / `dec3`.
    Ac3 { eac3: bool, config: Vec<u8> },
    /// Contenu de la box `dOps` (OpusSpecificBox).
    Opus { dops: Vec<u8> },
    /// MPEG Audio (MP1/MP2/MP3) : en-tête de la première trame, qui fixe fréquence et canaux.
    MpegAudio { first_header: [u8; 4] },
    /// AMR bande étroite (`samr`) ou large (`sawb`) : trames au format de stockage.
    Amr { wide: bool },
    /// Autre codec audio connu, non décodé ici (MP3, PCM…).
    Other([u8; 4]),
}

/// Unique édition non vide de la piste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mpeg4Edit {
    /// Début de la présentation, en unités de la piste.
    pub media_time: u64,
    /// Durée présentée, en unités du film (mvhd).
    pub duration: u64,
    pub movie_timescale: u32,
}

/// Champs iTunSMPB : délai de l'encodeur, remplissage final et durée utile, en échantillons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mpeg4Smpb {
    pub delay: u64,
    pub padding: u64,
    pub length: u64,
}

/// Valeurs par défaut des fragments (trex) de la piste.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FragmentDefaults {
    pub duration: u32,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct Mpeg4Track {
    pub id: u32,
    pub codec: Mpeg4Codec,
    /// Unités de temps par seconde (mdhd).
    pub timescale: u32,
    /// Valeurs déclarées par la description d'échantillons.
    pub sample_rate: u32,
    #[allow(dead_code)] // lu par les tests ; servira aux informations techniques
    pub channels: u16,
    pub edit: Option<Mpeg4Edit>,
    pub smpb: Option<Mpeg4Smpb>,
    pub table: SampleTable,
    /// Présent si le film est fragmenté (mvex).
    pub fragments: Option<FragmentDefaults>,
}

/// Lit `moov` et décrit la piste audio retenue.
pub(crate) fn read_audio_track(moov: &[u8]) -> io::Result<Mpeg4Track> {
    let movie_timescale = match child(moov, b"mvhd") {
        Some(mvhd) => {
            let mut reader = FieldReader::new(mvhd);
            let (version, _) = reader.full_box()?;
            reader.skip(if version == 1 { 16 } else { 8 })?;
            reader.u32()?
        }
        None => 0,
    };
    let smpb = read_smpb(moov);
    for trak in boxes(moov).filter(|item| &item.kind == b"trak") {
        let trak = trak.payload;
        let Some(stbl) = descendant(trak, &[b"mdia", b"minf", b"stbl"]) else {
            continue;
        };
        let Some(entry) = child(stbl, b"stsd").and_then(first_sample_entry) else {
            continue;
        };
        let Some((codec, sample_rate, channels)) = audio_entry(entry.0, entry.1)? else {
            continue;
        };
        let id = child(trak, b"tkhd").map_or(Ok(0), track_id)?;
        let timescale = descendant(trak, &[b"mdia", b"mdhd"])
            .ok_or_else(|| invalid_data("Box mdhd MPEG-4 absente"))
            .and_then(media_timescale)?;
        let fragments = child(moov, b"mvex").map(|mvex| fragment_defaults(mvex, id));
        // Film fragmenté : les tables du moov peuvent être vides ou absentes.
        let table = match SampleTable::from_stbl(stbl) {
            Ok(table) => table,
            Err(_) if fragments.is_some() => SampleTable::empty(),
            Err(error) => return Err(error),
        };
        return Ok(Mpeg4Track {
            id,
            codec,
            timescale,
            sample_rate,
            channels,
            edit: child(trak, b"edts").and_then(|edts| read_edit(edts, movie_timescale)),
            smpb,
            table,
            fragments,
        });
    }
    Err(unsupported("Aucune piste audio MPEG-4 décodable"))
}

fn track_id(tkhd: &[u8]) -> io::Result<u32> {
    let mut reader = FieldReader::new(tkhd);
    let (version, _) = reader.full_box()?;
    reader.skip(if version == 1 { 16 } else { 8 })?;
    reader.u32()
}

fn media_timescale(mdhd: &[u8]) -> io::Result<u32> {
    let mut reader = FieldReader::new(mdhd);
    let (version, _) = reader.full_box()?;
    reader.skip(if version == 1 { 16 } else { 8 })?;
    match reader.u32()? {
        0 => Err(invalid_data("Échelle de temps MPEG-4 nulle")),
        timescale => Ok(timescale),
    }
}

/// Première description d'échantillons : (type, contenu).
fn first_sample_entry(stsd: &[u8]) -> Option<([u8; 4], &[u8])> {
    let entries = stsd.get(8..)?;
    boxes(entries)
        .next()
        .map(|entry| (entry.kind, entry.payload))
}

/// Codec, fréquence et canaux d'une AudioSampleEntry ; `None` si ce n'est pas de l'audio connu.
fn audio_entry(kind: [u8; 4], entry: &[u8]) -> io::Result<Option<(Mpeg4Codec, u32, u16)>> {
    const OTHER_AUDIO: [&[u8; 4]; 17] = [
        b"ac-3", b"ec-3", b"fLaC", b"Opus", b".mp3", b"lpcm", b"raw ", b"twos", b"sowt", b"in24",
        b"in32", b"fl32", b"fl64", b"ulaw", b"alaw", b"NONE", b"dtsc",
    ];
    if &kind != b"mp4a" && &kind != b"alac" && &kind != b"samr" && &kind != b"sawb" && !OTHER_AUDIO.contains(&&kind) {
        return Ok(None);
    }
    let mut reader = FieldReader::new(entry);
    reader.skip(8)?; // SampleEntry : réservé et data_reference_index.
    let version = reader.u16()?;
    reader.skip(6)?;
    let mut channels = reader.u16()?;
    reader.skip(6)?;
    let mut sample_rate = reader.u32()? >> 16;
    match version {
        0 => {}
        1 => reader.skip(16)?,
        2 => {
            reader.skip(4)?;
            sample_rate = f64::from_bits(reader.u64()?) as u32;
            channels = reader.u32()?.min(u32::from(u16::MAX)) as u16;
            reader.skip(20)?;
        }
        _ => return Ok(None),
    }
    let children = reader.rest();
    // Configurations QuickTime rangées dans une box `wave`.
    let wave = child(children, b"wave").unwrap_or(&[]);
    let codec = match &kind {
        b"alac" => {
            let Some(config) = child(children, b"alac").or_else(|| child(wave, b"alac")) else {
                return Ok(None);
            };
            let cookie = config
                .get(4..)
                .ok_or_else(|| invalid_data("Box alac MPEG-4 tronquée"))?;
            Mpeg4Codec::Alac {
                cookie: cookie.to_vec(),
            }
        }
        b"ac-3" | b"ec-3" => {
            let eac3 = &kind == b"ec-3";
            let name = if eac3 { b"dec3" } else { b"dac3" };
            match child(children, name).or_else(|| child(wave, name)) {
                Some(config) => Mpeg4Codec::Ac3 {
                    eac3,
                    config: config.to_vec(),
                },
                None => Mpeg4Codec::Other(kind),
            }
        }
        b"fLaC" => {
            let Some(config) = child(children, b"dfLa") else {
                return Ok(None);
            };
            // FullBox (4) puis bloc STREAMINFO : en-tête (4) et contenu (34).
            let block = config.get(4..42).ok_or_else(|| invalid_data("Box dfLa MPEG-4 tronquée"))?;
            if block[0] & 0x7F != 0 || block[1..4] != [0, 0, 34] {
                return Err(invalid_data("Box dfLa sans STREAMINFO"));
            }
            Mpeg4Codec::Flac {
                stream_info: block[4..].to_vec(),
            }
        }
        b"mp4a" => {
            let Some(esds) = child(children, b"esds").or_else(|| child(wave, b"esds")) else {
                return Ok(None);
            };
            match read_esds(esds)? {
                Some((0x40 | 0x66..=0x68, config)) => Mpeg4Codec::Aac {
                    audio_specific_config: config.to_vec(),
                },
                Some((0x69 | 0x6B | 0xA5 | 0xA6 | 0xA9 | 0xAA..=0xAD | 0xDD, _)) => {
                    Mpeg4Codec::Other(kind)
                }
                _ => return Ok(None),
            }
        }
        b"samr" | b"sawb" => Mpeg4Codec::Amr { wide: &kind == b"sawb" },
        b"Opus" => match child(children, b"dOps") {
            Some(dops) => Mpeg4Codec::Opus { dops: dops.to_vec() },
            None => Mpeg4Codec::Other(kind),
        },
        _ => Mpeg4Codec::Other(kind),
    };
    Ok(Some((codec, sample_rate, channels)))
}

/// Descripteur MPEG-4 : tag, longueur sur 1 à 4 groupes de 7 bits, contenu et suite.
fn descriptor(bytes: &[u8]) -> io::Result<(u8, &[u8], &[u8])> {
    let tag = *bytes
        .first()
        .ok_or_else(|| invalid_data("Descripteur esds absent"))?;
    let mut length = 0usize;
    for index in 1..=4 {
        let byte = *bytes
            .get(index)
            .ok_or_else(|| invalid_data("Longueur esds tronquée"))?;
        length = (length << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            let rest = &bytes[index + 1..];
            // Certains encodeurs déclarent une longueur trop grande : on borne au contenu.
            let length = length.min(rest.len());
            return Ok((tag, &rest[..length], &rest[length..]));
        }
    }
    Err(invalid_data("Longueur esds supérieure à quatre octets"))
}

/// Type d'objet (OTI) et DecoderSpecificInfo d'une box esds.
pub(crate) fn read_esds(esds: &[u8]) -> io::Result<Option<(u8, &[u8])>> {
    let body = esds
        .get(4..)
        .ok_or_else(|| invalid_data("Box esds tronquée"))?;
    let (tag, es, _) = descriptor(body)?;
    if tag != 3 {
        return Ok(None);
    }
    let flags = *es
        .get(2)
        .ok_or_else(|| invalid_data("ES_Descriptor tronqué"))?;
    let mut offset = 3;
    if flags & 0x80 != 0 {
        offset += 2; // dependsOn_ES_ID
    }
    if flags & 0x40 != 0 {
        offset += 1 + usize::from(
            *es.get(offset)
                .ok_or_else(|| invalid_data("URL esds tronquée"))?,
        );
    }
    if flags & 0x20 != 0 {
        offset += 2; // OCR_ES_ID
    }
    let mut children = es.get(offset..).unwrap_or(&[]);
    while !children.is_empty() {
        let (tag, config, rest) = descriptor(children)?;
        children = rest;
        if tag != 4 {
            continue;
        }
        let object_type = *config
            .first()
            .ok_or_else(|| invalid_data("DecoderConfigDescriptor tronqué"))?;
        let mut specific = config.get(13..).unwrap_or(&[]);
        while !specific.is_empty() {
            let (tag, info, rest) = descriptor(specific)?;
            specific = rest;
            if tag == 5 {
                return Ok(Some((object_type, info)));
            }
        }
        return Ok(Some((object_type, &[])));
    }
    Ok(None)
}

/// Édition retenue : une seule édition non vide, à vitesse normale. Les éditions vides
/// (media_time = -1) en tête sont ignorées, comme le font les lecteurs audio usuels.
fn read_edit(edts: &[u8], movie_timescale: u32) -> Option<Mpeg4Edit> {
    let elst = child(edts, b"elst")?;
    let mut reader = FieldReader::new(elst);
    let (version, _) = reader.full_box().ok()?;
    let count = reader.u32().ok()?;
    let mut found = None;
    for _ in 0..count.min(1024) {
        let (duration, media_time) = if version == 1 {
            (reader.u64().ok()?, reader.u64().ok()? as i64)
        } else {
            (
                u64::from(reader.u32().ok()?),
                i64::from(reader.u32().ok()? as i32),
            )
        };
        let rate = reader.u32().ok()?;
        if media_time < 0 {
            continue;
        }
        if found.is_some() || rate != 0x0001_0000 {
            return None;
        }
        found = Some(Mpeg4Edit {
            media_time: media_time as u64,
            duration,
            movie_timescale,
        });
    }
    found
}

/// iTunSMPB dans moov/udta/meta/ilst (ou moov/meta/ilst).
fn read_smpb(moov: &[u8]) -> Option<Mpeg4Smpb> {
    let meta = descendant(moov, &[b"udta", b"meta"]).or_else(|| child(moov, b"meta"))?;
    // `meta` est une FullBox en MP4, une simple box en QuickTime.
    let items = match meta.get(4..8) {
        Some(b"hdlr") => meta,
        _ => meta.get(4..)?,
    };
    let ilst = child(items, b"ilst")?;
    for item in boxes(ilst).filter(|item| &item.kind == b"----") {
        let name = child(item.payload, b"name").and_then(|name| name.get(4..));
        if name != Some(b"iTunSMPB".as_slice()) {
            continue;
        }
        let text = child(item.payload, b"data").and_then(|data| data.get(8..))?;
        return parse_smpb(text);
    }
    None
}

/// Champs hexadécimaux : réservé, délai, remplissage, durée utile (64 bits), …
pub(crate) fn parse_smpb(text: &[u8]) -> Option<Mpeg4Smpb> {
    let text = std::str::from_utf8(text).ok()?;
    let mut fields = text
        .split(|character: char| character.is_ascii_whitespace() || character == '\0')
        .filter(|field| !field.is_empty())
        .map(|field| u64::from_str_radix(field, 16));
    let _reserved = fields.next()?.ok()?;
    Some(Mpeg4Smpb {
        delay: fields.next()?.ok()?,
        padding: fields.next()?.ok()?,
        length: fields.next()?.ok()?,
    })
}

fn fragment_defaults(mvex: &[u8], track_id: u32) -> FragmentDefaults {
    for trex in boxes(mvex).filter(|item| &item.kind == b"trex") {
        let mut reader = FieldReader::new(trex.payload);
        let fields = (|| -> io::Result<(u32, FragmentDefaults)> {
            reader.full_box()?;
            let id = reader.u32()?;
            reader.skip(4)?; // default_sample_description_index
            let duration = reader.u32()?;
            let size = reader.u32()?;
            Ok((id, FragmentDefaults { duration, size }))
        })();
        if let Ok((id, defaults)) = fields {
            if id == track_id {
                return defaults;
            }
        }
    }
    FragmentDefaults::default()
}

/// Ajoute à la table les échantillons de la piste décrits par un `moof` chargé en mémoire.
/// `moof_offset` est la position du premier octet de la box dans le fichier.
pub(crate) fn append_fragment(
    track: &mut Mpeg4Track,
    moof: &[u8],
    moof_offset: u64,
    file_len: u64,
    samples: &mut Vec<(u32, u32)>,
) -> io::Result<()> {
    let defaults = track.fragments.unwrap_or_default();
    for traf in boxes(moof).filter(|item| &item.kind == b"traf") {
        let Some(tfhd) = child(traf.payload, b"tfhd") else {
            continue;
        };
        let mut reader = FieldReader::new(tfhd);
        let (_, flags) = reader.full_box()?;
        if reader.u32()? != track.id {
            continue;
        }
        let base = if flags & 0x01 != 0 {
            reader.u64()?
        } else {
            moof_offset
        };
        if flags & 0x02 != 0 {
            reader.skip(4)?;
        }
        let duration = if flags & 0x08 != 0 {
            reader.u32()?
        } else {
            defaults.duration
        };
        let size = if flags & 0x10 != 0 {
            reader.u32()?
        } else {
            defaults.size
        };

        let mut next_offset = base;
        for trun in boxes(traf.payload).filter(|item| &item.kind == b"trun") {
            let mut reader = FieldReader::new(trun.payload);
            let (_, flags) = reader.full_box()?;
            let count = reader.u32()?;
            let offset = if flags & 0x001 != 0 {
                base.checked_add_signed(i64::from(reader.u32()? as i32))
                    .ok_or_else(|| invalid_data("Position trun MPEG-4 invalide"))?
            } else {
                next_offset
            };
            if flags & 0x004 != 0 {
                reader.skip(4)?;
            }
            let per_sample = [0x100, 0x200, 0x400, 0x800]
                .iter()
                .filter(|&&flag| flags & flag != 0)
                .count()
                * 4;
            // Nombre borné par les données présentes : par échantillon ou dans le fichier.
            let count = match per_sample {
                0 => u64::from(count)
                    .min(file_len / u64::from(size.max(1)))
                    .min(MAX_RUN_WITHOUT_FIELDS),
                width => u64::from(count).min((reader.remaining() / width) as u64),
            } as usize;
            samples.clear();
            let mut total = 0u64;
            for _ in 0..count {
                let duration = if flags & 0x100 != 0 {
                    reader.u32()?
                } else {
                    duration
                };
                let size = if flags & 0x200 != 0 {
                    reader.u32()?
                } else {
                    size
                };
                reader.skip(if flags & 0x400 != 0 { 4 } else { 0 })?;
                reader.skip(if flags & 0x800 != 0 { 4 } else { 0 })?;
                samples.push((size, duration));
                total += u64::from(size);
            }
            track.table.append_run(offset, samples);
            next_offset = offset.saturating_add(total);
        }
    }
    Ok(())
}
