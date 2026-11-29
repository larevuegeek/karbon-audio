//! Décodeur de paquets AC-3 / E-AC-3 d'une piste MPEG-4 (ISO/IEC 14496-12, annexe F de
//! ETSI TS 102 366) : un échantillon = une unité d'accès (trame indépendante et dépendants).
//! La configuration de sortie vient de la box `dac3` ou `dec3` (§ F.4, F.6).

use super::ac3_frame_decoder::{Ac3FrameDecoder, split_unit};
use super::ac3_header::parse_sync_header;
use super::ac3_layout::{StreamLocations, chan_loc_mask};
use super::ac3_tables::SAMPLE_RATES;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, invalid_data};
use std::io;

pub(crate) struct Ac3PacketDecoder {
    frame: Ac3FrameDecoder,
}

/// Fréquence et emplacements annoncés par `dac3` (AC-3) ou `dec3` (E-AC-3).
fn read_config(eac3: bool, config: &[u8]) -> io::Result<(Option<u32>, u64)> {
    let mut reader = BitReader::new(config);
    if eac3 {
        reader.skip_bits(13 + 3)?; // data_rate, num_ind_sub
    }
    let fscod = reader.read_bits(2)? as usize;
    reader.skip_bits(5)?; // bsid
    if eac3 {
        reader.skip_bits(2)?; // reserved, asvc
    }
    reader.skip_bits(3)?; // bsmod
    let acmod = reader.read_bits(3)? as u8;
    let lfe = reader.read_bit()?;
    let mut mask = StreamLocations::new(acmod, lfe, None).mask();
    if eac3 {
        reader.skip_bits(3)?;
        if reader.read_bits(4)? > 0 {
            mask |= chan_loc_mask(reader.read_bits(9)? as u16);
        }
    }
    Ok((SAMPLE_RATES.get(fscod).copied(), mask))
}

/// Configuration `dac3` / `dec3` reconstituée d'après l'en-tête de la première trame, pour
/// les conteneurs qui n'en portent pas (CAF) : `(eac3, config)`. Seuls la fréquence, `acmod`
/// et `lfeon` sont renseignés ; les dépendants E-AC-3 sont décrits par leurs propres trames.
pub(crate) fn config_from_frame(frame: &[u8]) -> Option<(bool, Vec<u8>)> {
    let header = parse_sync_header(frame)?;
    // Fréquences réduites de l'E-AC-3 : `fscod` = 3, la fréquence vient de la piste.
    let fscod: u64 = match header.sample_rate {
        48_000 => 0,
        44_100 => 1,
        32_000 => 2,
        _ => 3,
    };
    let (acmod, lfe, bsid) = (u64::from(header.acmod), u64::from(header.lfe), u64::from(header.bsid));
    let (bits, len) = if header.eac3 {
        // data_rate, num_ind_sub, fscod, bsid, reserved + asvc, bsmod, acmod, lfeon,
        // reserved, num_dep_sub, reserved : 40 bits.
        ((fscod << 22) | (bsid << 17) | (acmod << 9) | (lfe << 8), 5)
    } else {
        // fscod, bsid, bsmod, acmod, lfeon, bit_rate_code, reserved : 24 bits.
        ((fscod << 22) | (bsid << 17) | (acmod << 11) | (lfe << 10), 3)
    };
    let bytes = bits.to_be_bytes();
    Some((header.eac3, bytes[8 - len..].to_vec()))
}

impl Ac3PacketDecoder {
    /// `config` : contenu de la box `dac3` / `dec3` ; `sample_rate` : valeur de la piste.
    pub(crate) fn new(eac3: bool, config: &[u8], sample_rate: u32) -> io::Result<Self> {
        let (rate, mask) = read_config(eac3, config)?;
        let rate = rate.or((sample_rate > 0).then_some(sample_rate));
        let rate = rate.ok_or_else(|| invalid_data("Fréquence AC-3 inconnue"))?;
        Ok(Self {
            frame: Ac3FrameDecoder::new(rate, mask),
        })
    }
}

impl PacketDecoder for Ac3PacketDecoder {
    fn spec(&self) -> AudioSpec {
        self.frame.spec()
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let samples = split_unit(packet).map_or(1536, |frames| frames.frames[0].1.samples());
        let frames = match self.frame.decode(packet) {
            Ok(frames) => frames,
            // Paquet illisible : masqué, la durée de la piste est conservée.
            Err(_) => self.frame.conceal(samples),
        };
        Ok(AudioBlock {
            spec: self.frame.spec(),
            frames,
            planes: AudioPlanes::Float(self.frame.planes()),
        })
    }

    fn reset(&mut self) {
        self.frame.reset();
    }
}
