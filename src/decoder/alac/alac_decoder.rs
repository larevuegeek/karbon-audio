//! Décodage d'un paquet ALAC : suite d'éléments (SCE, CPE, LFE…) jusqu'à END.
//! Référence : ALACDecoder.cpp d'Apple (code source publié sous licence Apache 2.0).
//! Sortie planaire en entiers alignés à droite, dans l'ordre de canaux WAVE.

use super::alac_config::{AlacConfig, channel_map};
use super::alac_predictor::{integrate, unpredict};
use super::alac_rice::{RiceParams, decode_residuals};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{
    AudioBlock, AudioPlanes, AudioSpec, PacketDecoder, SampleFormat, invalid_data, unsupported,
};
use std::io;

const TAG_SCE: u32 = 0;
const TAG_CPE: u32 = 1;
const TAG_CCE: u32 = 2;
const TAG_LFE: u32 = 3;
const TAG_DSE: u32 = 4;
const TAG_PCE: u32 = 5;
const TAG_FIL: u32 = 6;

/// En-tête de prédiction d'un canal compressé.
struct ChannelHeader {
    mode: u32,
    shift: u32,
    rice: RiceParams,
    order: usize,
    coefs: [i16; 32],
}

pub(crate) struct AlacDecoder {
    config: AlacConfig,
    spec: AudioSpec,
    /// Plan de sortie de chaque canal ALAC.
    map: &'static [usize],
    planes: Vec<Vec<i32>>,
    /// Échantillons écrits dans chaque plan par le paquet courant.
    written: [usize; 8],
    /// Octets de poids faible transmis à part (« shift »), entrelacés pour une paire.
    low_bytes: Vec<u16>,
}

impl AlacDecoder {
    pub(crate) fn new(cookie: &[u8]) -> io::Result<Self> {
        let config = AlacConfig::parse(cookie)?;
        let frame_length = config.frame_length as usize;
        Ok(Self {
            spec: AudioSpec {
                sample_rate: config.sample_rate,
                channels: u16::from(config.channels),
                format: SampleFormat::Int {
                    bits: config.bit_depth,
                },
            },
            map: channel_map(config.channels),
            planes: vec![vec![0; frame_length]; usize::from(config.channels)],
            written: [0; 8],
            low_bytes: vec![0; 2 * frame_length],
            config,
        })
    }

    fn read_channel_header(&self, reader: &mut BitReader<'_>) -> io::Result<ChannelHeader> {
        let mode = reader.read_bits(4)?;
        let shift = reader.read_bits(4)?;
        let factor = reader.read_bits(3)?;
        let order = reader.read_bits(5)? as usize;
        let mut coefs = [0i16; 32];
        for coef in &mut coefs[..order] {
            *coef = reader.read_signed(16)? as i16;
        }
        Ok(ChannelHeader {
            mode,
            shift,
            rice: RiceParams {
                mean: u32::from(self.config.mb),
                k_limit: u32::from(self.config.kb),
                factor: (factor * u32::from(self.config.pb)) >> 2,
            },
            order,
            coefs,
        })
    }

    /// Décode un élément mono (`second` absent) ou une paire ; renvoie son nombre d'échantillons.
    fn decode_element(
        &mut self,
        reader: &mut BitReader<'_>,
        first: usize,
        second: Option<usize>,
    ) -> io::Result<usize> {
        let _instance = reader.read_bits(4)?;
        if reader.read_bits(12)? != 0 {
            return Err(invalid_data("En-tête d'élément ALAC invalide"));
        }
        let partial = reader.read_bit()?;
        let shift = 8 * reader.read_bits(2)?;
        let escape = reader.read_bit()?;
        let bit_depth = u32::from(self.config.bit_depth);
        if shift >= 24 || shift >= bit_depth {
            return Err(invalid_data("Décalage ALAC invalide"));
        }
        let count = if partial {
            reader.read_bits(32)? as usize
        } else {
            self.config.frame_length as usize
        };
        if count > self.config.frame_length as usize {
            return Err(invalid_data("Trame ALAC plus longue que annoncé"));
        }
        let pair = second.is_some();
        self.written[first] = count;
        if let Some(second) = second {
            self.written[second] = count;
        }

        if escape {
            // Échantillons en clair, entrelacés pour une paire.
            match second {
                None => {
                    for sample in &mut self.planes[first][..count] {
                        *sample = reader.read_signed(bit_depth)?;
                    }
                }
                Some(second) => {
                    let [left, right] = self
                        .planes
                        .get_disjoint_mut([first, second])
                        .map_err(|_| invalid_data("Canaux ALAC en double"))?;
                    for (left, right) in left[..count].iter_mut().zip(&mut right[..count]) {
                        *left = reader.read_signed(bit_depth)?;
                        *right = reader.read_signed(bit_depth)?;
                    }
                }
            }
            return Ok(count);
        }

        // Un bit de plus par canal d'une paire, pour le mixage stéréo.
        let bits = bit_depth - shift + u32::from(pair);
        if bits > 32 {
            return Err(invalid_data(
                "Largeur d'échantillon ALAC supérieure à 32 bits",
            ));
        }
        let mix_bits = reader.read_bits(8)?;
        let mix_weight = reader.read_signed(8)?;
        if !pair && (mix_bits != 0 || mix_weight != 0) {
            return Err(invalid_data("Mixage ALAC sur un canal mono"));
        }
        let mut first_header = self.read_channel_header(reader)?;
        let mut second_header = match pair {
            true => Some(self.read_channel_header(reader)?),
            false => None,
        };
        let low_count = if pair { 2 * count } else { count };
        if shift > 0 {
            for value in &mut self.low_bytes[..low_count] {
                *value = reader.read_bits(shift)? as u16;
            }
        }

        decode_channel(
            reader,
            &mut self.planes[first][..count],
            &mut first_header,
            bits,
        )?;
        if let (Some(second), Some(header)) = (second, second_header.as_mut()) {
            decode_channel(reader, &mut self.planes[second][..count], header, bits)?;
            let [left, right] = self
                .planes
                .get_disjoint_mut([first, second])
                .map_err(|_| invalid_data("Canaux ALAC en double"))?;
            let (left, right) = (&mut left[..count], &mut right[..count]);
            if mix_weight != 0 {
                if mix_bits > 31 {
                    return Err(invalid_data("Mixage ALAC invalide"));
                }
                unmix(left, right, mix_weight, mix_bits);
            }
            if shift > 0 {
                let low = self.low_bytes[..low_count].chunks_exact(2);
                for ((left, right), low) in left.iter_mut().zip(right.iter_mut()).zip(low) {
                    *left = (*left << shift) | i32::from(low[0]);
                    *right = (*right << shift) | i32::from(low[1]);
                }
            }
        } else if shift > 0 {
            let low = &self.low_bytes[..count];
            for (sample, &low) in self.planes[first][..count].iter_mut().zip(low) {
                *sample = (*sample << shift) | i32::from(low);
            }
        }
        Ok(count)
    }

    fn decode_packet(&mut self, packet: &[u8]) -> io::Result<usize> {
        let mut reader = BitReader::new(packet);
        let channels = usize::from(self.config.channels);
        let map = self.map;
        self.written = [0; 8];
        let mut next = 0;
        let mut frames = 0;
        loop {
            match reader.read_bits(3)? {
                TAG_SCE | TAG_LFE => {
                    frames = self.decode_element(&mut reader, map[next], None)?;
                    next += 1;
                }
                TAG_CPE => {
                    // Une paire qui dépasse le nombre de canaux termine le paquet.
                    if next + 2 > channels {
                        break;
                    }
                    frames = self.decode_element(&mut reader, map[next], Some(map[next + 1]))?;
                    next += 2;
                }
                TAG_DSE => {
                    let _instance = reader.read_bits(4)?;
                    let aligned = reader.read_bit()?;
                    let mut count = reader.read_bits(8)?;
                    if count == 255 {
                        count += reader.read_bits(8)?;
                    }
                    if aligned {
                        reader.align_to_byte();
                    }
                    reader.skip_bits(8 * count as usize)?;
                }
                TAG_FIL => {
                    let mut count = reader.read_bits(4)?;
                    if count == 15 {
                        count = 14 + reader.read_bits(8)?;
                    }
                    reader.skip_bits(8 * count as usize)?;
                }
                TAG_CCE | TAG_PCE => return Err(unsupported("Élément ALAC non pris en charge")),
                _ => break, // END (7)
            }
            if next >= channels {
                break;
            }
        }
        // Canaux absents ou plus courts que le dernier élément : silence.
        for (plane, &written) in self.planes.iter_mut().zip(&self.written) {
            if written < frames {
                plane[written..frames].fill(0);
            }
        }
        Ok(frames)
    }
}

/// Résidus puis prédiction d'un canal compressé.
fn decode_channel(
    reader: &mut BitReader<'_>,
    samples: &mut [i32],
    header: &mut ChannelHeader,
    bits: u32,
) -> io::Result<()> {
    decode_residuals(reader, samples, header.rice, bits)?;
    match header.mode {
        0 => {}
        // Mode 15 : intégration préalable du premier ordre.
        15 => integrate(samples, bits),
        _ => return Err(invalid_data("Mode de prédiction ALAC invalide")),
    }
    unpredict(
        samples,
        &mut header.coefs[..header.order],
        header.shift,
        bits,
    );
    Ok(())
}

/// Reconstruit gauche/droite depuis le mixage pondéré de l'encodeur.
fn unmix(left: &mut [i32], right: &mut [i32], weight: i32, bits: u32) {
    for (left, right) in left.iter_mut().zip(right.iter_mut()) {
        let u = *left;
        let v = *right;
        let l = u
            .wrapping_add(v)
            .wrapping_sub(weight.wrapping_mul(v) >> bits);
        *left = l;
        *right = l.wrapping_sub(v);
    }
}

impl PacketDecoder for AlacDecoder {
    fn spec(&self) -> AudioSpec {
        self.spec
    }

    fn decode(&mut self, packet: &[u8]) -> io::Result<AudioBlock<'_>> {
        let frames = self.decode_packet(packet)?;
        Ok(AudioBlock {
            spec: self.spec,
            frames,
            planes: AudioPlanes::Int(&self.planes),
        })
    }

    /// Chaque paquet ALAC est indépendant : aucun état à oublier.
    fn reset(&mut self) {}
}
