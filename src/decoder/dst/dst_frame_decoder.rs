//! Décodage d'une trame DST complète en DSD, un plan d'octets MSB-first par canal.
//! Pour chaque échantillon, canal par canal : prédiction par le filtre du segment, choix de
//! la probabilité d'après |prédiction| / 8 dans la table du segment (ou ½ pour les premiers
//! bits en demi-probabilité), décodage arithmétique du résidu, bit = signe ⊕ résidu.
//! La boucle est instanciée pour chaque nombre de tables de filtre (1 à 16) : les octets de
//! l'état sont extraits par des décalages constants. Aucune allocation par trame.

use super::dst_arithmetic_decoder::DstArithmeticDecoder;
use super::dst_frame::{
    DST_MAX_CHANNELS, DST_MAX_FILTER_LENGTH, DST_MAX_PTABLE_LENGTH, DstFrameHeader, DstFrameKind, DstSegmentation,
};
use super::dst_prediction::{DST_INITIAL_STATUS, DST_TABLES_PER_FILTER, DstPrediction, dst_predict_fixed};
use crate::decoder::invalid_data;
use std::io;

/// Table de probabilité étendue à 64 entrées (la dernière valeur répétée).
type Probabilities = [u32; DST_MAX_PTABLE_LENGTH];

pub(crate) struct DstFrameDecoder {
    channels: usize,
    /// Octets par canal et par trame.
    frame_bytes: usize,
    header: DstFrameHeader,
    prediction: DstPrediction,
    probabilities: Vec<Probabilities>,
}

/// Canal en cours de décodage sur une plage d'octets où ses segments ne changent pas.
#[derive(Clone, Copy)]
struct Lane<'a> {
    tables: &'a [[i16; 256]],
    probabilities: &'a Probabilities,
    status: u128,
}

/// Inverse les 7 bits de poids faible (probabilité du bit d'amorce, tirée du premier
/// coefficient du premier filtre).
fn reverse_seven_bits(value: i32) -> u32 {
    (value as u32 & 0x7F).reverse_bits() >> 25
}

/// Segment contenant l'octet `byte` et fin de ce segment (en octets).
fn segment_at(segmentation: &DstSegmentation, channel: usize, byte: usize, frame_bytes: usize) -> (usize, usize) {
    let count = segmentation.counts[channel].max(1);
    let starts = &segmentation.starts[channel][..count];
    let segment = starts.iter().rposition(|&start| start <= byte).unwrap_or(0);
    let end = starts.get(segment + 1).copied().unwrap_or(frame_bytes);
    (segmentation.tables[channel][segment], end)
}

/// Décode les octets `bytes` de tous les canaux avec `N` tables de filtre.
/// `half_limit` : échantillons en demi-probabilité par canal (0 hors du début de trame).
#[inline(always)]
fn decode_bytes<'a, const N: usize>(
    lanes: &mut [Lane<'a>],
    decoder: &mut DstArithmeticDecoder,
    planes: &mut [Vec<u8>],
    bytes: std::ops::Range<usize>,
    half_limit: &[usize; DST_MAX_CHANNELS],
) -> io::Result<()> {
    let fixed_tables = |lane: &Lane<'a>| -> io::Result<&'a [[i16; 256]; N]> {
        let tables = lane.tables.get(..N).and_then(|tables| tables.try_into().ok());
        tables.ok_or_else(|| invalid_data("Filtre DST invalide"))
    };
    let first = lanes.first().ok_or_else(|| invalid_data("Canal DST absent"))?;
    let mut fixed = [(fixed_tables(first)?, first.probabilities, first.status); DST_MAX_CHANNELS];
    for (target, lane) in fixed.iter_mut().zip(lanes.iter()) {
        *target = (fixed_tables(lane)?, lane.probabilities, lane.status);
    }
    let lanes_fixed = &mut fixed[..lanes.len()];
    let with_half = half_limit.iter().any(|&limit| limit > bytes.start * 8);
    for byte in bytes {
        for bit in 0..8 {
            let sample = byte * 8 + bit;
            for (channel, (tables, probabilities, status)) in lanes_fixed.iter_mut().enumerate() {
                let predict = dst_predict_fixed(tables, *status);
                let index = ((i32::from(predict).unsigned_abs() >> 3) as usize).min(DST_MAX_PTABLE_LENGTH - 1);
                let probability = if with_half && sample < half_limit[channel] { 128 } else { probabilities[index] };
                let residual = decoder.decode(probability);
                *status = (*status << 1) | u128::from((predict < 0) ^ residual);
            }
        }
        for (plane, (_, _, status)) in planes.iter_mut().zip(lanes_fixed.iter()) {
            plane[byte] = *status as u8;
        }
    }
    for (lane, (_, _, status)) in lanes.iter_mut().zip(lanes_fixed.iter()) {
        lane.status = *status;
    }
    Ok(())
}

impl DstFrameDecoder {
    pub(crate) fn new(channels: usize, frame_bytes: usize) -> io::Result<Self> {
        if channels == 0 || channels > DST_MAX_CHANNELS {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "DST : 1 à 6 canaux"));
        }
        let header = DstFrameHeader::new(channels);
        let prediction = DstPrediction::new(header.filter_lengths.len());
        let probabilities = vec![[0; DST_MAX_PTABLE_LENGTH]; header.ptable_lengths.len()];
        Ok(Self {
            channels,
            frame_bytes,
            header,
            prediction,
            probabilities,
        })
    }

    /// Décode `frame` dans les `frame_bytes` premiers octets de chaque plan.
    pub(crate) fn decode(&mut self, frame: &[u8], planes: &mut [Vec<u8>]) -> io::Result<()> {
        let channels = self.channels;
        let frame_bytes = self.frame_bytes;
        let arithmetic_bit = match self.header.read(frame, channels, frame_bytes)? {
            DstFrameKind::Plain => {
                let data = frame
                    .get(1..1 + frame_bytes * channels)
                    .ok_or_else(|| invalid_data("Trame DSD non compressée incomplète"))?;
                for (channel, plane) in planes[..channels].iter_mut().enumerate() {
                    for (target, frame) in plane[..frame_bytes].iter_mut().zip(data.chunks_exact(channels)) {
                        *target = frame[channel];
                    }
                }
                return Ok(());
            }
            DstFrameKind::Coded { arithmetic_bit } => arithmetic_bit,
        };
        let header = &self.header;
        let mut tables = 1;
        for filter in 0..header.filters.table_count {
            let coefficients = &header.filter_coefficients[filter * DST_MAX_FILTER_LENGTH..];
            self.prediction.build(filter, &coefficients[..header.filter_lengths[filter]]);
            tables = tables.max(self.prediction.used(filter));
        }
        for (table, probabilities) in self.probabilities[..header.ptables.table_count].iter_mut().enumerate() {
            let values = &header.ptable_values[table * DST_MAX_PTABLE_LENGTH..][..header.ptable_lengths[table]];
            let last = values.last().copied().unwrap_or(128);
            for (index, probability) in probabilities.iter_mut().enumerate() {
                *probability = values.get(index).copied().unwrap_or(last) as u32;
            }
        }

        let mut half_limit = [0usize; DST_MAX_CHANNELS];
        let mut statuses = [DST_INITIAL_STATUS; DST_MAX_CHANNELS];
        for channel in 0..channels {
            // Le premier segment (au moins 1024 échantillons) couvre toujours ces bits.
            if header.half_probability[channel] {
                half_limit[channel] = header.filter_lengths[header.filters.tables[channel][0]];
            }
        }
        let mut decoder = DstArithmeticDecoder::new(frame, arithmetic_bit);
        // Bit d'amorce, sans effet sur la sortie.
        decoder.decode(reverse_seven_bits(header.filter_coefficients[0]) + 1);

        // Plages d'octets où aucun canal ne change de filtre ni de table.
        let mut start = 0;
        while start < frame_bytes {
            let mut end = frame_bytes;
            let mut lanes = [Lane { tables: &[], probabilities: &self.probabilities[0], status: 0 }; DST_MAX_CHANNELS];
            for (channel, lane) in lanes[..channels].iter_mut().enumerate() {
                let (filter, filter_end) = segment_at(&header.filters, channel, start, frame_bytes);
                let (ptable, ptable_end) = segment_at(&header.ptables, channel, start, frame_bytes);
                end = end.min(filter_end).min(ptable_end);
                *lane = Lane {
                    tables: &self.prediction.filter(filter)[..DST_TABLES_PER_FILTER],
                    probabilities: &self.probabilities[ptable],
                    status: statuses[channel],
                };
            }
            let lanes = &mut lanes[..channels];
            let range = start..end.max(start + 1);
            match tables {
                1 => decode_bytes::<1>(lanes, &mut decoder, planes, range, &half_limit),
                2 => decode_bytes::<2>(lanes, &mut decoder, planes, range, &half_limit),
                3 => decode_bytes::<3>(lanes, &mut decoder, planes, range, &half_limit),
                4 => decode_bytes::<4>(lanes, &mut decoder, planes, range, &half_limit),
                5 => decode_bytes::<5>(lanes, &mut decoder, planes, range, &half_limit),
                6 => decode_bytes::<6>(lanes, &mut decoder, planes, range, &half_limit),
                7 => decode_bytes::<7>(lanes, &mut decoder, planes, range, &half_limit),
                8 => decode_bytes::<8>(lanes, &mut decoder, planes, range, &half_limit),
                9 => decode_bytes::<9>(lanes, &mut decoder, planes, range, &half_limit),
                10 => decode_bytes::<10>(lanes, &mut decoder, planes, range, &half_limit),
                11 => decode_bytes::<11>(lanes, &mut decoder, planes, range, &half_limit),
                12 => decode_bytes::<12>(lanes, &mut decoder, planes, range, &half_limit),
                13 => decode_bytes::<13>(lanes, &mut decoder, planes, range, &half_limit),
                14 => decode_bytes::<14>(lanes, &mut decoder, planes, range, &half_limit),
                15 => decode_bytes::<15>(lanes, &mut decoder, planes, range, &half_limit),
                _ => decode_bytes::<16>(lanes, &mut decoder, planes, range, &half_limit),
            }?;
            for (status, lane) in statuses.iter_mut().zip(lanes.iter()) {
                *status = lane.status;
            }
            start = end.max(start + 1);
        }
        Ok(())
    }
}
