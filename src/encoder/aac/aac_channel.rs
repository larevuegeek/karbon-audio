//! Flux d'un canal AAC (individual_channel_stream) : quantification des bandes,
//! enchaînement des facteurs d'échelle, sections de livres de Huffman, coût exact en bits
//! et écriture (ISO/IEC 14496-3, 4.4.2.7).

use super::aac_analysis::WindowSequence;
use super::aac_codebooks::{ESC_BOOK, FORBIDDEN, ZERO_BOOK, band_bits, scalefactor_bits, write_band, write_scalefactor};
use super::aac_quantizer::{SILENT, quantize, search_scalefactor};
use crate::util::bit_writer::BitWriter;
use std::ops::Range;

/// Découpage d'une trame : une fenêtre longue, ou huit courtes (chacune son groupe).
#[derive(Debug, Clone, Copy)]
pub(super) struct Layout {
    pub sequence: WindowSequence,
    pub windows: usize,
    pub window_length: usize,
    /// Débuts des bandes d'une fenêtre, puis la fin.
    pub bands: &'static [u16],
    /// Bandes codées (au-delà : coupées, la bande passante).
    pub max_sfb: usize,
}

impl Layout {
    pub(super) fn band_count(&self) -> usize {
        self.windows * self.max_sfb
    }

    /// Coefficients de la bande `band` de la fenêtre `window`.
    pub(super) fn range(&self, window: usize, band: usize) -> Range<usize> {
        let offset = window * self.window_length;
        offset + usize::from(self.bands[band])..offset + usize::from(self.bands[band + 1])
    }

    /// (bits du champ de longueur, valeur d'échappement) des sections.
    fn section_length_field(&self) -> (u32, usize) {
        if self.sequence.is_short() { (3, 7) } else { (5, 31) }
    }

    /// Bits de ics_info.
    pub(super) fn info_bits(&self) -> u32 {
        if self.sequence.is_short() { 1 + 2 + 1 + 4 + 7 } else { 1 + 2 + 1 + 6 + 1 }
    }

    pub(super) fn write_info(&self, writer: &mut BitWriter) {
        writer.write(0, 1); // ics_reserved_bit
        writer.write(self.sequence as u32, 2);
        writer.write(0, 1); // window_shape : sinus
        if self.sequence.is_short() {
            writer.write(self.max_sfb as u32, 4);
            writer.write(0, 7); // scale_factor_grouping : chaque fenêtre est son groupe
        } else {
            writer.write(self.max_sfb as u32, 6);
            writer.write(0, 1); // predictor_data_present
        }
    }
}

/// Amplitudes d'un spectre et leurs puissances 3/4, calculées une fois par trame.
pub(super) struct Prepared {
    magnitudes: Vec<f32>,
    powered: Vec<f32>,
    negative: Vec<bool>,
}

impl Prepared {
    pub(super) fn new(spectrum: &[f32]) -> Self {
        let magnitudes: Vec<f32> = spectrum.iter().map(|value| value.abs()).collect();
        Self {
            powered: magnitudes.iter().map(|value| value.powf(0.75)).collect(),
            magnitudes,
            negative: spectrum.iter().map(|&value| value < 0.0).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Section {
    book: u8,
    length: usize,
}

/// Un canal codé, prêt à écrire.
pub(super) struct ChannelCode {
    global_gain: i32,
    /// Par bande (fenêtre × max_sfb + bande).
    books: Vec<u8>,
    scalefactors: Vec<i32>,
    /// Par fenêtre.
    sections: Vec<Vec<Section>>,
    values: Vec<i32>,
    /// Bits du canal, de global_gain à la fin des données spectrales.
    pub bits: u32,
}

/// Quantifie un canal avec des seuils de bruit multipliés par `relax`.
pub(super) fn code_channel(prepared: &Prepared, thresholds: &[f32], relax: f32, layout: &Layout) -> ChannelCode {
    let count = layout.band_count();
    let mut quantized = vec![0i32; prepared.magnitudes.len()];
    let mut scalefactors = vec![SILENT; count];
    let mut nonzero = vec![false; count];

    let band_quantize = |index: usize, scalefactor: Option<i32>, quantized: &mut [i32]| {
        let (window, band) = (index / layout.max_sfb, index % layout.max_sfb);
        let range = layout.range(window, band);
        let (magnitudes, powered) = (&prepared.magnitudes[range.clone()], &prepared.powered[range.clone()]);
        let target = &mut quantized[range];
        let scalefactor =
            scalefactor.unwrap_or_else(|| search_scalefactor(magnitudes, powered, thresholds[index] * relax, target));
        quantize(magnitudes, powered, scalefactor, target);
        (scalefactor, target.iter().any(|&value| value != 0))
    };

    for index in 0..count {
        (scalefactors[index], nonzero[index]) = band_quantize(index, None, &mut quantized);
    }

    // Deux facteurs codés consécutifs ne s'écartent pas de plus de 60.
    let mut previous: Option<i32> = None;
    for index in 0..count {
        if !nonzero[index] {
            continue;
        }
        if let Some(previous) = previous {
            let bounded = scalefactors[index].clamp(previous - 60, previous + 60).clamp(0, 255);
            if bounded != scalefactors[index] {
                (scalefactors[index], nonzero[index]) = band_quantize(index, Some(bounded), &mut quantized);
            }
        }
        if nonzero[index] {
            previous = Some(scalefactors[index]);
        }
    }

    let values: Vec<i32> =
        quantized.iter().zip(&prepared.negative).map(|(&value, &negative)| if negative { -value } else { value }).collect();

    // Coût de chaque bande dans chaque livre.
    let costs: Vec<[u32; 12]> = (0..count)
        .map(|index| {
            let range = layout.range(index / layout.max_sfb, index % layout.max_sfb);
            std::array::from_fn(|book| band_bits(book as u8, &values[range.clone()]))
        })
        .collect();

    let (length_bits, escape) = layout.section_length_field();
    let header = |length: usize| 4 + length_bits * (length / escape) as u32 + length_bits;
    let mut books = vec![ZERO_BOOK; count];
    let mut sections = Vec::with_capacity(layout.windows);
    let mut bits = 8 + 3; // global_gain, puis pulse, tns et gain control absents
    for window in 0..layout.windows {
        let window_costs = &costs[window * layout.max_sfb..(window + 1) * layout.max_sfb];
        let mut window_sections = Vec::new();
        let mut band = 0;
        for (book, length, cost) in plan_sections(window_costs, &header) {
            books[window * layout.max_sfb + band..window * layout.max_sfb + band + length].fill(book);
            window_sections.push(Section { book, length });
            bits += header(length) + cost;
            band += length;
        }
        sections.push(window_sections);
    }

    // Facteurs des bandes codées ; une bande nulle mise dans une section garde le précédent.
    // global_gain est le point de départ des écarts : le premier facteur codé.
    let global_gain = (0..count)
        .find(|&index| books[index] != ZERO_BOOK && nonzero[index])
        .map_or(100, |index| scalefactors[index]);
    let mut last = global_gain;
    for index in 0..count {
        if books[index] == ZERO_BOOK {
            continue;
        }
        if !nonzero[index] {
            scalefactors[index] = last;
        }
        bits += scalefactor_bits(scalefactors[index] - last);
        last = scalefactors[index];
    }

    ChannelCode { global_gain, books, scalefactors, sections, values, bits }
}

/// Sections d'une fenêtre : chaque bande dans son meilleur livre, puis fusion gloutonne des
/// sections voisines tant qu'elle économise des bits. Rend (livre, bandes, bits spectraux).
fn plan_sections(costs: &[[u32; 12]], header: &dyn Fn(usize) -> u32) -> Vec<(u8, usize, u32)> {
    let best = |bands: &[[u32; 12]]| -> (u8, u64) {
        (0..=ESC_BOOK)
            .map(|book| (book, bands.iter().map(|cost| u64::from(cost[usize::from(book)])).sum::<u64>()))
            .min_by_key(|&(_, cost)| cost)
            .unwrap_or((ZERO_BOOK, 0))
    };
    // (début, longueur, livre, coût)
    let mut sections: Vec<(usize, usize, u8, u64)> = costs
        .iter()
        .enumerate()
        .map(|(band, cost)| {
            let (book, bits) = best(std::slice::from_ref(cost));
            (band, 1, book, bits)
        })
        .collect();

    loop {
        let mut chosen: Option<(usize, u8, u64)> = None;
        let mut best_gain = 0i64;
        for index in 0..sections.len().saturating_sub(1) {
            let (start, first_length, _, first_cost) = sections[index];
            let (_, second_length, _, second_cost) = sections[index + 1];
            let length = first_length + second_length;
            let (book, cost) = best(&costs[start..start + length]);
            if cost >= u64::from(FORBIDDEN) {
                continue;
            }
            let separate = first_cost + second_cost + u64::from(header(first_length) + header(second_length));
            let gain = separate as i64 - (cost + u64::from(header(length))) as i64;
            if gain > best_gain {
                best_gain = gain;
                chosen = Some((index, book, cost));
            }
        }
        let Some((index, book, cost)) = chosen else { break };
        let (_, second_length, _, _) = sections.remove(index + 1);
        let section = &mut sections[index];
        section.1 += second_length;
        section.2 = book;
        section.3 = cost;
    }

    sections.into_iter().map(|(_, length, book, cost)| (book, length, cost as u32)).collect()
}

/// Écrit le canal. `with_info` : canal seul (SCE), dont ics_info suit global_gain ; dans
/// une paire à fenêtre commune, ics_info est écrit une fois, avant les deux canaux.
pub(super) fn write_channel(writer: &mut BitWriter, code: &ChannelCode, layout: &Layout, with_info: bool) {
    writer.write(code.global_gain as u32, 8);
    if with_info {
        layout.write_info(writer);
    }

    let (length_bits, escape) = layout.section_length_field();
    for window_sections in &code.sections {
        for section in window_sections {
            writer.write(u32::from(section.book), 4);
            let mut length = section.length;
            while length >= escape {
                writer.write(escape as u32, length_bits);
                length -= escape;
            }
            writer.write(length as u32, length_bits);
        }
    }

    let mut last = code.global_gain;
    for (index, &book) in code.books.iter().enumerate() {
        if book != ZERO_BOOK {
            write_scalefactor(writer, code.scalefactors[index] - last);
            last = code.scalefactors[index];
        }
    }

    writer.write(0, 3); // pulse_data_present, tns_data_present, gain_control_data_present

    for (index, &book) in code.books.iter().enumerate() {
        if book != ZERO_BOOK {
            let range = layout.range(index / layout.max_sfb, index % layout.max_sfb);
            write_band(writer, book, &code.values[range]);
        }
    }
}
