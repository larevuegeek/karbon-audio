//! En-tête de trame AC-3 (A/52 § 4.3.1-4.3.2) et E-AC-3 (annexe E § E.1.2.1-E.1.2.2) :
//! synchronisation, taille, fréquence et configuration des canaux, puis lecture complète du
//! BSI jusqu'aux blocs audio. Les métadonnées de mixage et d'information sont sautées.

use super::ac3_tables::{REDUCED_SAMPLE_RATES, SAMPLE_RATES, frame_words};
use super::ac3_bit_reader::Ac3BitReader;
use std::io;

/// Octets nécessaires pour reconnaître une trame et connaître sa taille.
pub(crate) const SYNC_HEADER_LEN: usize = 8;

/// Canaux pleine bande par mode `acmod` (tableau 4.3).
pub(super) const ACMOD_CHANNELS: [usize; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ac3Header {
    pub eac3: bool,
    /// 0 : indépendant, 1 : dépendant, 2 : AC-3 converti (E-AC-3 seulement).
    pub stream_type: u8,
    pub substream_id: u8,
    /// Taille de la trame en octets.
    pub frame_len: usize,
    pub sample_rate: u32,
    /// Indice du seuil d'audition : `fscod`, ou `fscod2` aux fréquences réduites.
    pub rate_code: u8,
    pub blocks: usize,
    pub acmod: u8,
    pub lfe: bool,
    pub bsid: u8,
}

impl Ac3Header {
    pub(crate) fn samples(&self) -> usize {
        self.blocks * 256
    }
}

/// Reconnaît un en-tête à partir des 8 premiers octets (ordre big-endian).
pub(crate) fn parse_sync_header(bytes: &[u8]) -> Option<Ac3Header> {
    let bytes: &[u8; SYNC_HEADER_LEN] = bytes.get(..SYNC_HEADER_LEN)?.try_into().ok()?;
    if bytes[0] != 0x0B || bytes[1] != 0x77 {
        return None;
    }
    let bsid = bytes[5] >> 3;
    match bsid {
        0..=10 => {
            let fscod = bytes[4] >> 6;
            let frmsizecod = bytes[4] & 0x3F;
            let frame_len = frame_words(fscod, frmsizecod)? * 2;
            let acmod = bytes[6] >> 5;
            // lfeon suit cmixlev, surmixlev et dsurmod selon le mode.
            let mut skip = 0;
            if acmod & 1 != 0 && acmod != 1 {
                skip += 2;
            }
            if acmod & 4 != 0 {
                skip += 2;
            }
            if acmod == 2 {
                skip += 2;
            }
            let word = u16::from_be_bytes([bytes[6], bytes[7]]);
            let lfe = (word >> (12 - skip)) & 1 != 0;
            Some(Ac3Header {
                eac3: false,
                stream_type: 0,
                substream_id: 0,
                frame_len,
                sample_rate: SAMPLE_RATES[usize::from(fscod)] >> bsid.saturating_sub(8),
                rate_code: fscod,
                blocks: 6,
                acmod,
                lfe,
                bsid,
            })
        }
        11..=16 => {
            let stream_type = bytes[2] >> 6;
            if stream_type == 3 {
                return None;
            }
            let substream_id = (bytes[2] >> 3) & 7;
            let words = ((usize::from(bytes[2] & 7) << 8) | usize::from(bytes[3])) + 1;
            let fscod = bytes[4] >> 6;
            let code = (bytes[4] >> 4) & 3;
            let (sample_rate, rate_code, blocks) = if fscod == 3 {
                // fscod2 remplace numblkscod : fréquence réduite, six blocs.
                (*REDUCED_SAMPLE_RATES.get(usize::from(code))?, code, 6)
            } else {
                (SAMPLE_RATES[usize::from(fscod)], fscod, [1, 2, 3, 6][usize::from(code)])
            };
            // Une trame doit au moins contenir l'en-tête et le CRC.
            if words < 4 {
                return None;
            }
            Some(Ac3Header {
                eac3: true,
                stream_type,
                substream_id,
                frame_len: words * 2,
                sample_rate,
                rate_code,
                blocks,
                acmod: (bytes[4] >> 1) & 7,
                lfe: bytes[4] & 1 != 0,
                bsid,
            })
        }
        _ => None,
    }
}

/// Champs du BSI utiles au décodage.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Bsi {
    /// Carte de canaux d'un sous-flux dépendant (tableau E.1.4), bit 15 = gauche.
    pub channel_map: Option<u16>,
}

/// Lit syncinfo et BSI ; le lecteur est laissé au début des blocs (AC-3) ou de audfrm (E-AC-3).
pub(super) fn read_bsi(reader: &mut Ac3BitReader<'_>, header: &Ac3Header) -> io::Result<Bsi> {
    if header.eac3 {
        read_eac3_bsi(reader, header)
    } else {
        read_ac3_bsi(reader, header)
    }
}

fn skip_if(reader: &mut Ac3BitReader<'_>, bits: u32) -> io::Result<()> {
    if reader.bit() {
        reader.skip(bits as usize);
    }
    Ok(())
}

fn read_ac3_bsi(reader: &mut Ac3BitReader<'_>, header: &Ac3Header) -> io::Result<Bsi> {
    // syncword, crc1, fscod, frmsizecod, bsid, bsmod, acmod.
    reader.skip(16 + 16 + 8 + 5 + 3 + 3);
    let acmod = header.acmod;
    if acmod & 1 != 0 && acmod != 1 {
        reader.skip(2);
    }
    if acmod & 4 != 0 {
        reader.skip(2);
    }
    if acmod == 2 {
        reader.skip(2);
    }
    reader.skip(1); // lfeon, déjà connu.
    // dialnorm, compr, langcod, mixlevel et roomtyp ; une seconde fois en mode 1+1.
    for _ in 0..if acmod == 0 { 2 } else { 1 } {
        reader.skip(5);
        skip_if(reader, 8)?;
        skip_if(reader, 8)?;
        skip_if(reader, 7)?;
    }
    reader.skip(2); // copyrightb, origbs
    skip_if(reader, 14)?; // timecod1 (ou xbsi1 de l'annexe D, même taille)
    skip_if(reader, 14)?; // timecod2 (ou xbsi2)
    if reader.bit() {
        let length = reader.bits(6) as usize + 1;
        reader.skip(length * 8);
    }
    Ok(Bsi { channel_map: None })
}

fn read_eac3_bsi(reader: &mut Ac3BitReader<'_>, header: &Ac3Header) -> io::Result<Bsi> {
    // syncword, strmtyp, substreamid, frmsiz, fscod, numblkscod, acmod, lfeon, bsid.
    reader.skip(16 + 2 + 3 + 11 + 2 + 2 + 3 + 1 + 5);
    let acmod = header.acmod;
    reader.skip(5); // dialnorm
    skip_if(reader, 8)?; // compr
    if acmod == 0 {
        reader.skip(5);
        skip_if(reader, 8)?;
    }
    let mut channel_map = None;
    if header.stream_type == 1 && reader.bit() {
        channel_map = Some(reader.bits(16) as u16);
    }
    if reader.bit() {
        // Métadonnées de mixage.
        if acmod > 2 {
            reader.skip(2);
        }
        if acmod & 1 != 0 && acmod > 2 {
            reader.skip(6);
        }
        if acmod & 4 != 0 {
            reader.skip(6);
        }
        if header.lfe {
            skip_if(reader, 5)?;
        }
        if header.stream_type == 0 {
            skip_if(reader, 6)?; // pgmscl
            if acmod == 0 {
                skip_if(reader, 6)?;
            }
            skip_if(reader, 6)?; // extpgmscl
            match reader.bits(2) {
                1 => reader.skip(5),
                2 => reader.skip(12),
                3 => {
                    let length = reader.bits(5) as usize + 2;
                    reader.skip(length * 8);
                }
                _ => {}
            }
            if acmod < 2 {
                skip_if(reader, 14)?; // panmean, paninfo
                if acmod == 0 {
                    skip_if(reader, 14)?;
                }
            }
            if reader.bit() {
                // Configuration de mixage par bloc.
                if header.blocks == 1 {
                    reader.skip(5);
                } else {
                    for _ in 0..header.blocks {
                        skip_if(reader, 5)?;
                    }
                }
            }
        }
    }
    if reader.bit() {
        // Métadonnées d'information.
        reader.skip(5); // bsmod, copyrightb, origbs
        if acmod == 2 {
            reader.skip(4);
        }
        if acmod >= 6 {
            reader.skip(2);
        }
        skip_if(reader, 8)?; // mixlevel, roomtyp, adconvtyp
        if acmod == 0 {
            skip_if(reader, 8)?;
        }
        if header.sample_rate >= 32_000 {
            reader.skip(1); // sourcefscod
        }
    }
    if header.stream_type == 0 && header.blocks != 6 {
        reader.skip(1); // convsync
    }
    if header.stream_type == 2 {
        let blkid = header.blocks == 6 || reader.bit();
        if blkid {
            reader.skip(6); // frmsizecod
        }
    }
    if reader.bit() {
        let length = reader.bits(6) as usize + 1;
        reader.skip(length * 8);
    }
    Ok(Bsi { channel_map })
}

#[cfg(test)]
#[path = "ac3_header_tests.rs"]
mod tests;
