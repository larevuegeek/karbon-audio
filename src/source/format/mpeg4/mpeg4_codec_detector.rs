//! Identification du codec de la première piste audio MPEG-4.
//! Parcours ciblé des boxes par seek : aucun paquet audio ni pochette n'est chargé.
//!
//! Références : registre MP4RA, descriptions MPEG-4 de FFmpeg (libavformat/isom.c),
//! et ALACMagicCookieDescription.txt d'Apple. Ce module ne décode pas l'audio.

use std::io::{self, Read, Seek, SeekFrom};

use crate::source::codec::AudioCodec;

const MAX_READ: usize = 64 * 1024;
const MAX_CONFIG: usize = 4096;

#[derive(Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    content: u64,
    end: u64,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct BoxReader<'a, S> {
    source: &'a mut S,
    remaining: usize,
}

impl<S: Read + Seek> BoxReader<'_, S> {
    // false signifie que le budget est épuisé : le codec restera Unknown.
    fn read_at(&mut self, position: u64, end: u64, bytes: &mut [u8]) -> io::Result<bool> {
        if position > end || bytes.len() as u64 > end - position {
            return Err(invalid("Champ MPEG-4 hors de sa box"));
        }
        if bytes.len() > self.remaining {
            return Ok(false);
        }
        self.remaining -= bytes.len();
        self.source.seek(SeekFrom::Start(position))?;
        self.source.read_exact(bytes)?;
        Ok(true)
    }

    fn box_at(&mut self, start: u64, parent_end: u64) -> io::Result<Option<BoxHeader>> {
        if start == parent_end {
            return Ok(None);
        }
        let mut header = [0; 8];
        if !self.read_at(start, parent_end, &mut header)? {
            return Ok(None);
        }
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
        let mut header_len = 8;
        if size == 1 {
            let mut extended = [0; 8];
            if !self.read_at(start + 8, parent_end, &mut extended)? {
                return Ok(None);
            }
            size = u64::from_be_bytes(extended);
            header_len = 16;
        } else if size == 0 {
            size = parent_end - start;
        }
        let end = start
            .checked_add(size)
            .ok_or_else(|| invalid("Taille MPEG-4 trop grande"))?;
        if size < header_len || end > parent_end {
            return Err(invalid(
                "Taille MPEG-4 hors des limites du parent ou du fichier",
            ));
        }
        Ok(Some(BoxHeader {
            kind: header[4..8].try_into().unwrap(),
            content: start + header_len,
            end,
        }))
    }

    fn child(&mut self, parent: BoxHeader, kind: &[u8; 4]) -> io::Result<Option<BoxHeader>> {
        let mut position = parent.content;
        while let Some(child) = self.box_at(position, parent.end)? {
            if &child.kind == kind {
                return Ok(Some(child));
            }
            position = child.end;
        }
        Ok(None)
    }

    fn track_codec(&mut self, mdia: BoxHeader) -> io::Result<AudioCodec> {
        let mut parent = mdia;
        for kind in [b"minf", b"stbl", b"stsd"] {
            let Some(child) = self.child(parent, kind)? else {
                return Ok(AudioCodec::Unknown);
            };
            parent = child;
        }
        let mut header = [0; 8]; // Version/drapeaux, puis nombre de descriptions.
        if !self.read_at(parent.content, parent.end, &mut header)? || header[..4] != [0; 4] {
            return Ok(AudioCodec::Unknown);
        }
        let count = u32::from_be_bytes(header[4..8].try_into().unwrap());
        let mut position = parent.content + 8;
        let mut codec = AudioCodec::Unknown;
        for index in 0..count {
            let Some(entry) = self.box_at(position, parent.end)? else {
                if self.remaining < 8 {
                    return Ok(AudioCodec::Unknown);
                }
                return Err(invalid("Description stsd manquante"));
            };
            let current = self.sample_codec(entry)?;
            // Plusieurs descriptions de codecs différents demandent de lire les
            // tables d'échantillons : nous n'en choisissons pas une arbitrairement.
            if current == AudioCodec::Unknown || (index > 0 && current != codec) {
                return Ok(AudioCodec::Unknown);
            }
            codec = current;
            position = entry.end;
        }
        Ok(codec)
    }

    fn sample_codec(&mut self, entry: BoxHeader) -> io::Result<AudioCodec> {
        if matches!(&entry.kind, b"ac-3" | b"ec-3") {
            return self.ac3_codec(entry);
        }
        if &entry.kind == b"samr" {
            return Ok(AudioCodec::AmrNb);
        }
        if &entry.kind == b"sawb" {
            return Ok(AudioCodec::AmrWb);
        }
        if !matches!(&entry.kind, b"mp4a" | b"alac" | b"fLaC" | b"Opus") {
            return Ok(AudioCodec::Unknown); // Entrées chiffrées et autres codecs à venir.
        }
        let mut sample = [0; 28];
        if !self.read_at(entry.content, entry.end, &mut sample)? {
            return Ok(AudioCodec::Unknown);
        }
        // AudioSampleEntry : version QuickTime après les 8 octets SampleEntry.
        let extension_len = match u16::from_be_bytes([sample[8], sample[9]]) {
            0 => 0,
            1 => 16,
            _ => return Ok(AudioCodec::Unknown),
        };
        let children = BoxHeader {
            content: entry
                .content
                .checked_add(28 + extension_len)
                .ok_or_else(|| invalid("Position AudioSampleEntry trop grande"))?,
            ..entry
        };
        if children.content > entry.end {
            return Err(invalid("AudioSampleEntry tronquée"));
        }
        if &entry.kind == b"Opus" {
            // OpusSpecificBox : version 0, canaux, pré-saut, fréquence, gain, famille.
            let Some(config) = self.child(children, b"dOps")? else {
                return Ok(AudioCodec::Unknown);
            };
            let mut dops = [0; 11];
            if !self.read_at(config.content, config.end, &mut dops)? {
                return Ok(AudioCodec::Unknown);
            }
            let channels = dops[1];
            return Ok(if dops[0] == 0 && channels > 0 && (dops[10] != 0 || channels <= 2) {
                AudioCodec::Opus
            } else {
                AudioCodec::Unknown
            });
        }
        if &entry.kind == b"fLaC" {
            let Some(config) = self.child(children, b"dfLa")? else {
                return Ok(AudioCodec::Unknown);
            };
            // FullBox (4), puis en-tête du premier bloc : STREAMINFO, 34 octets.
            let mut head = [0; 8];
            if !self.read_at(config.content, config.end, &mut head)? {
                return Ok(AudioCodec::Unknown);
            }
            return Ok(if head[..4] == [0; 4] && head[4] & 0x7F == 0 && head[5..8] == [0, 0, 34] {
                AudioCodec::Flac
            } else {
                AudioCodec::Unknown
            });
        }
        if &entry.kind == b"alac" {
            let Some(config) = self.child(children, b"alac")? else {
                return Ok(AudioCodec::Unknown);
            };
            let mut cookie = [0; 28]; // FullBox (4) + ALACSpecificConfig (24).
            if !self.read_at(config.content, config.end, &mut cookie)? {
                return Ok(AudioCodec::Unknown);
            }
            return Ok(if cookie[..4] == [0; 4] {
                AudioCodec::Alac
            } else {
                AudioCodec::Unknown
            });
        }
        let esds = match self.child(children, b"esds")? {
            Some(config) => Some(config),
            None => match self.child(children, b"wave")? {
                Some(wave) => self.child(wave, b"esds")?,
                None => None,
            },
        };
        let Some(esds) = esds else {
            return Ok(AudioCodec::Unknown);
        };
        let length = esds.end - esds.content;
        if length > MAX_CONFIG as u64 {
            return Ok(AudioCodec::Unknown);
        }
        let mut bytes = vec![0; length as usize];
        if !self.read_at(esds.content, esds.end, &mut bytes)? {
            return Ok(AudioCodec::Unknown);
        }
        codec_from_esds(&bytes)
    }
}

impl<S: Read + Seek> BoxReader<'_, S> {
    /// Entrées `ac-3` / `ec-3` (ETSI TS 102 366 annexe F) : reconnues par leur box `dac3` /
    /// `dec3` (version d'AudioSampleEntry 0 ou 1).
    fn ac3_codec(&mut self, entry: BoxHeader) -> io::Result<AudioCodec> {
        let mut sample = [0; 28];
        if !self.read_at(entry.content, entry.end, &mut sample)? {
            return Ok(AudioCodec::Unknown);
        }
        let extension_len = match u16::from_be_bytes([sample[8], sample[9]]) {
            0 => 0,
            1 => 16,
            _ => return Ok(AudioCodec::Unknown),
        };
        let children = BoxHeader {
            content: entry
                .content
                .checked_add(28 + extension_len)
                .ok_or_else(|| invalid("Position AudioSampleEntry trop grande"))?,
            ..entry
        };
        if children.content > entry.end {
            return Err(invalid("AudioSampleEntry tronquée"));
        }
        let (kind, codec) = if &entry.kind == b"ac-3" {
            (b"dac3", AudioCodec::Ac3)
        } else {
            (b"dec3", AudioCodec::Eac3)
        };
        Ok(match self.child(children, kind)? {
            Some(_) => codec,
            None => AudioCodec::Unknown,
        })
    }
}

pub(crate) fn read_mpeg4_codec(
    source: &mut (impl Read + Seek),
    start: u64,
) -> io::Result<AudioCodec> {
    let end = source.seek(SeekFrom::End(0))?;
    let mut reader = BoxReader {
        source,
        remaining: MAX_READ,
    };
    let file = BoxHeader {
        kind: *b"file",
        content: start,
        end,
    };
    let Some(moov) = reader.child(file, b"moov")? else {
        return Ok(AudioCodec::Unknown);
    };
    let mut position = moov.content;
    while let Some(track) = reader.box_at(position, moov.end)? {
        position = track.end;
        if &track.kind != b"trak" {
            continue;
        }
        let Some(mdia) = reader.child(track, b"mdia")? else {
            continue;
        };
        let Some(hdlr) = reader.child(mdia, b"hdlr")? else {
            continue;
        };
        let mut handler = [0; 12];
        if !reader.read_at(hdlr.content, hdlr.end, &mut handler)? {
            return Ok(AudioCodec::Unknown);
        }
        if handler[..4] == [0; 4] && &handler[8..12] == b"soun" {
            return reader.track_codec(mdia);
        }
    }
    Ok(AudioCodec::Unknown)
}

// Descripteurs MPEG-4 : un tag, puis une longueur sur 1 à 4 groupes de 7 bits.
// Les tranches retournées restent strictement dans la longueur déclarée.
fn descriptor(bytes: &[u8]) -> io::Result<(u8, &[u8], &[u8])> {
    let tag = *bytes.first().ok_or_else(|| invalid("Tag esds manquant"))?;
    let mut length = 0usize;
    for index in 1..=4 {
        let byte = *bytes
            .get(index)
            .ok_or_else(|| invalid("Longueur esds tronquée"))?;
        length = (length << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            let rest = &bytes[index + 1..];
            let payload = rest
                .get(..length)
                .ok_or_else(|| invalid("Descripteur esds tronqué"))?;
            return Ok((tag, payload, &rest[length..]));
        }
    }
    Err(invalid("Longueur esds supérieure à quatre octets"))
}

fn codec_from_esds(bytes: &[u8]) -> io::Result<AudioCodec> {
    let version = bytes
        .get(..4)
        .ok_or_else(|| invalid("FullBox esds tronquée"))?;
    if version != [0; 4] {
        return Ok(AudioCodec::Unknown);
    }
    let (tag, es, _) = descriptor(&bytes[4..])?;
    if tag != 3 {
        return Ok(AudioCodec::Unknown);
    }
    let flags = *es.get(2).ok_or_else(|| invalid("ES_Descriptor tronqué"))?;
    let mut offset = 3;
    if flags & 0x80 != 0 {
        offset += 2;
    } // dependsOn_ES_ID
    if flags & 0x40 != 0 {
        let length = *es.get(offset).ok_or_else(|| invalid("URL esds tronquée"))?;
        offset += 1 + usize::from(length);
    }
    if flags & 0x20 != 0 {
        offset += 2;
    } // OCR_ES_ID
    let mut children = es
        .get(offset..)
        .ok_or_else(|| invalid("Champs ES_Descriptor tronqués"))?;
    while !children.is_empty() {
        let (tag, config, rest) = descriptor(children)?;
        children = rest;
        if tag != 4 {
            continue;
        }
        if config.len() < 13 {
            return Err(invalid("DecoderConfigDescriptor tronqué"));
        }
        // streamType = 5 : audio. Le bit de poids faible, réservé, devrait valoir 1 ; certains
        // encodeurs l'écrivent à 0 (FATE sbr_edit_end) : il n'est pas exigé, comme FFmpeg.
        if config[1] >> 2 != 5 {
            return Ok(AudioCodec::Unknown);
        }
        match config[0] {
            0x66..=0x68 => return Ok(AudioCodec::Aac), // MPEG-2 AAC Main / LC / SSR.
            0x40 => {} // MPEG-4 Audio : lire aussi AudioSpecificConfig.
            _ => return Ok(AudioCodec::Unknown),
        }
        let mut specific = &config[13..];
        while !specific.is_empty() {
            let (tag, asc, rest) = descriptor(specific)?;
            specific = rest;
            if tag != 5 {
                continue;
            }
            if asc.len() < 2 {
                return Err(invalid("AudioSpecificConfig tronquée"));
            }
            let object_type = match asc[0] >> 3 {
                31 => 32 + ((asc[0] & 7) << 3) + (asc[1] >> 5),
                value => value,
            };
            // Familles AAC, SBR/PS et variantes ER. Les autres objets MPEG-4
            // (CELP, ALS, layers MPEG, etc.) ne deviennent pas AAC par défaut.
            return Ok(
                if matches!(object_type, 1..=6 | 17 | 19 | 20 | 23 | 29 | 39) {
                    AudioCodec::Aac
                } else {
                    AudioCodec::Unknown
                },
            );
        }
    }
    Ok(AudioCodec::Unknown)
}

#[cfg(test)]
#[path = "mpeg4_codec_detector_tests.rs"]
mod tests;
