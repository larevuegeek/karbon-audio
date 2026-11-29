//! Décodage d'une trame APE : CRC et drapeaux, valeurs résiduelles, filtres NN, prédicteur,
//! puis recomposition gauche/droite (X = milieu, Y = différence) et contrôle du CRC.
//! Versions ≥ 3.93 : décodage par tranches de 4 608 blocs, l'état persistant d'une tranche à
//! l'autre (une trame « insane » couvre 1 179 648 blocs). Versions antérieures : la trame
//! entière d'un coup, ses canaux étant codés l'un après l'autre.

use super::ape_crc::crc_samples;
use super::ape_header::ApeHeader;
use super::ape_legacy_predictor::decode_legacy_channel;
use super::ape_nn_filter::{ApeNnFilter, filter_levels};
use super::ape_predictor::{ApePredictor3930, ApePredictor3950};
use super::ape_range_decoder::{ApeRangeDecoder, ApeRice, OVERRUN_MARGIN};
use super::ape_rice_decoder::{decode_array_3800, decode_value_3860};
use crate::decoder::bit_reader::BitReader;
use crate::decoder::invalid_data;
use std::io;

/// Blocs décodés par tranche (versions ≥ 3.93).
pub(super) const CHUNK_BLOCKS: usize = 4608;

// Drapeaux de trame : canal gauche (ou unique) muet, canal droit muet, pseudo-stéréo.
const LEFT_SILENCE: u32 = 1;
const RIGHT_SILENCE: u32 = 2;
const PSEUDO_STEREO: u32 = 4;

/// Données de trame épuisées avant la fin du décodage (fichier tronqué).
pub(super) fn truncated_frame() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "Trame APE tronquée")
}

/// Recompose gauche (plan 0) et droite (plan 1) depuis X (milieu) et Y (différence),
/// rangés dans cet ordre si `x_first`, sinon Y d'abord.
fn recombine(planes: &mut [Vec<i32>], count: usize, x_first: bool) {
    let [first, second] = planes else { return };
    for (first, second) in first[..count].iter_mut().zip(second[..count].iter_mut()) {
        let (x, y) = if x_first { (*first, *second) } else { (*second, *first) };
        let left = x.wrapping_sub(y / 2);
        *first = left;
        *second = left.wrapping_add(y);
    }
}

pub(super) struct ApeFrameDecoder {
    version: u16,
    compression: u16,
    channels: usize,
    bits: u32,
    planes: Vec<Vec<i32>>,
    range: ApeRangeDecoder,
    rice: [ApeRice; 2],
    filters: [Vec<ApeNnFilter>; 2],
    predictor: ApePredictor3950,
    predictor_3930: [ApePredictor3930; 2],
    crc: u32,
    stored_crc: u32,
    flags: u32,
    /// Blocs de la trame courante restant à rendre.
    remaining: usize,
    /// Prédiction 64 bits (`Some(true)`) ou 32 bits modulaire, une fois établie par le CRC
    /// (24 et 32 bits ; 16 bits et moins : toujours 32 bits).
    wide: Option<bool>,
    /// Valeurs résiduelles gardées pour un second essai, tant que le mode est inconnu.
    saved: Vec<Vec<i32>>,
    /// La trame qui vient de se terminer a un CRC faux.
    corrupt: bool,
}

impl ApeFrameDecoder {
    pub(super) fn new(header: &ApeHeader) -> Self {
        let channels = usize::from(header.channels);
        let capacity = if header.version < 3930 {
            header.blocks_per_frame as usize
        } else {
            CHUNK_BLOCKS
        };
        let filters = || {
            if header.version < 3930 {
                Vec::new()
            } else {
                filter_levels(header.compression)
                    .iter()
                    .map(|&(order, shift)| ApeNnFilter::new(order, shift, header.version))
                    .collect()
            }
        };
        Self {
            version: header.version,
            compression: header.compression,
            channels,
            bits: u32::from(header.bits),
            planes: vec![vec![0; capacity]; channels],
            range: ApeRangeDecoder::default(),
            rice: [ApeRice::new(); 2],
            filters: [filters(), filters()],
            predictor: ApePredictor3950::new(header.bits > 16),
            predictor_3930: [ApePredictor3930::new(); 2],
            crc: 0,
            stored_crc: 0,
            flags: 0,
            remaining: 0,
            wide: (header.bits <= 16).then_some(false),
            saved: if header.bits > 16 { vec![Vec::new(); channels] } else { Vec::new() },
            corrupt: false,
        }
    }

    pub(super) fn planes(&self) -> &[Vec<i32>] {
        &self.planes
    }

    pub(super) fn planes_mut(&mut self) -> &mut [Vec<i32>] {
        &mut self.planes
    }

    pub(super) fn in_frame(&self) -> bool {
        self.remaining > 0
    }

    /// Indique (une fois) que la trame terminée avait un CRC faux ; ses blocs ont été rendus.
    pub(super) fn take_corrupt(&mut self) -> bool {
        std::mem::take(&mut self.corrupt)
    }

    pub(super) fn abandon(&mut self) {
        self.remaining = 0;
    }

    /// Lit l'en-tête de trame à `start_bit` dans `data` (mots déjà remis dans l'ordre du flux).
    /// Avant 3.93, décode aussi la trame entière.
    /// `truncated` : la trame est coupée par la fin du fichier.
    pub(super) fn begin(&mut self, data: &[u8], start_bit: usize, blocks: usize, truncated: bool) -> io::Result<()> {
        self.remaining = 0;
        self.crc = u32::MAX;
        self.rice = [ApeRice::new(); 2];
        if self.version >= 3900 {
            let mut position = start_bit / 8;
            let mut word = || {
                let bytes = data.get(position..position + 4).ok_or_else(truncated_frame)?;
                position += 4;
                Ok::<u32, io::Error>(u32::from_be_bytes(bytes.try_into().unwrap()))
            };
            self.stored_crc = word()?;
            self.flags = 0;
            if self.stored_crc & 0x8000_0000 != 0 {
                self.stored_crc &= 0x7FFF_FFFF;
                self.flags = word()?;
            }
            // Le premier octet après l'en-tête est ignoré.
            self.range = ApeRangeDecoder::default();
            self.range.margin = if truncated { 0 } else { OVERRUN_MARGIN };
            self.range.start(data, position + 1);
        } else {
            let mut reader = BitReader::new(data);
            let eof = |error: io::Error| match error.kind() {
                io::ErrorKind::UnexpectedEof => truncated_frame(),
                _ => error,
            };
            reader.skip_bits(start_bit).map_err(eof)?;
            self.stored_crc = reader.read_bits(32).map_err(eof)?;
            self.flags = 0;
            if self.version > 3820 && self.stored_crc & 0x8000_0000 != 0 {
                self.stored_crc &= 0x7FFF_FFFF;
                self.flags = reader.read_bits(32).map_err(eof)?;
            }
            if blocks > self.planes[0].len() {
                return Err(invalid_data("Trame APE trop longue"));
            }
            self.decode_legacy_bits(&mut reader, blocks).map_err(eof)?;
        }
        for filter in self.filters.iter_mut().flatten() {
            filter.reset();
        }
        self.predictor.reset();
        self.predictor_3930 = [ApePredictor3930::new(); 2];
        self.remaining = blocks;
        if (3900..3930).contains(&self.version) {
            if blocks > self.planes[0].len() {
                return Err(invalid_data("Trame APE trop longue"));
            }
            self.decode_legacy_range(data, blocks)?;
        }
        Ok(())
    }

    fn is_mono(&self) -> bool {
        self.channels == 1 || self.flags & PSEUDO_STEREO != 0
    }

    fn is_silent(&self) -> bool {
        let silence = LEFT_SILENCE | RIGHT_SILENCE;
        if self.is_mono() {
            self.flags & silence != 0
        } else {
            self.flags & silence == silence
        }
    }

    /// Versions 3.80 à 3.89 : canaux codés en flux de bits, l'un après l'autre.
    fn decode_legacy_bits(&mut self, reader: &mut BitReader<'_>, blocks: usize) -> io::Result<()> {
        let arrays = if self.is_silent() {
            0
        } else if self.is_mono() {
            1
        } else {
            2
        };
        for channel in 0..arrays {
            let output = &mut self.planes[channel][..blocks];
            if self.version < 3860 {
                decode_array_3800(reader, output)?;
            } else {
                let rice = &mut self.rice[channel];
                let capped = self.version > 3880;
                for value in output.iter_mut() {
                    *value = decode_value_3860(reader, rice, capped)?;
                }
            }
        }
        self.finish_legacy(blocks);
        Ok(())
    }

    /// Versions 3.90 à 3.92 : décodeur d'intervalle, mais canaux l'un après l'autre.
    fn decode_legacy_range(&mut self, data: &[u8], blocks: usize) -> io::Result<()> {
        if !self.is_silent() {
            let mono = self.is_mono();
            for value in self.planes[0][..blocks].iter_mut() {
                *value = self.range.decode_value_3900(data, &mut self.rice[0], self.version);
            }
            if !mono {
                self.range.restart(data);
                for value in self.planes[1][..blocks].iter_mut() {
                    *value = self.range.decode_value_3900(data, &mut self.rice[1], self.version);
                }
            }
            self.check_range()?;
        }
        self.finish_legacy(blocks);
        Ok(())
    }

    /// Prédiction et recomposition d'une trame ancienne ; le premier tableau est X.
    fn finish_legacy(&mut self, blocks: usize) {
        if self.is_silent() {
            for plane in &mut self.planes {
                plane[..blocks].fill(0);
            }
        } else if self.is_mono() {
            decode_legacy_channel(&mut self.planes[0][..blocks], self.version, self.compression);
            self.copy_mono(blocks);
        } else {
            for plane in &mut self.planes {
                decode_legacy_channel(&mut plane[..blocks], self.version, self.compression);
            }
            recombine(&mut self.planes, blocks, true);
        }
    }

    fn copy_mono(&mut self, blocks: usize) {
        if let [mono, copy] = &mut self.planes[..] {
            copy[..blocks].copy_from_slice(&mono[..blocks]);
        }
    }

    fn check_range(&self) -> io::Result<()> {
        if self.range.overrun {
            Err(truncated_frame())
        } else if self.range.invalid {
            Err(invalid_data("Valeur résiduelle APE invalide"))
        } else {
            Ok(())
        }
    }


    /// Décode les blocs suivants de la trame ; renvoie leur nombre (valides dans `planes`).
    /// `partial` : la trame est coupée par la fin du fichier ; ses tranches complètes sont
    /// rendues sans contrôle du CRC.
    pub(super) fn decode(&mut self, data: &[u8], partial: bool) -> io::Result<usize> {
        if self.version < 3930 {
            let count = self.remaining;
            self.truncate(count);
            self.finish(count);
            return Ok(count);
        }
        if self.wide.is_none() && self.version >= 3950 {
            return self.decode_whole_frame(data, partial);
        }
        let count = self.remaining.min(CHUNK_BLOCKS);
        self.decode_values(data, 0, count);
        self.check_range()?;
        self.reconstruct(count);
        self.truncate(count);
        self.finish(count);
        Ok(count)
    }

    /// 24 et 32 bits, mode de prédiction encore inconnu : la trame entière est décodée en
    /// 64 bits, puis, si le CRC échoue et qu'un dépassement a eu lieu, à nouveau en 32 bits
    /// modulaires (encodeurs plus anciens). Un mode qui a fait ses preuves est conservé.
    fn decode_whole_frame(&mut self, data: &[u8], partial: bool) -> io::Result<usize> {
        let total = self.remaining;
        for plane in self.planes.iter_mut().chain(&mut self.saved) {
            if plane.len() < total {
                plane.resize(total, 0);
            }
        }
        let mut done = 0;
        while done < total && !self.range.overrun {
            let count = (total - done).min(CHUNK_BLOCKS);
            self.decode_values(data, done, count);
            if !self.range.overrun {
                done += count;
            }
        }
        if self.range.invalid {
            return Err(invalid_data("Valeur résiduelle APE invalide"));
        }
        if self.range.overrun {
            if !partial || done == 0 {
                return Err(truncated_frame());
            }
            // Fichier tronqué : les tranches complètes, sans CRC à vérifier.
            self.reconstruct(done);
            self.truncate(done);
            self.remaining = 0;
            return Ok(done);
        }
        for (saved, plane) in self.saved.iter_mut().zip(&self.planes) {
            saved[..total].copy_from_slice(&plane[..total]);
        }
        let initial_crc = self.crc;
        self.reconstruct(total);
        self.truncate(total);
        let sensitive = self.predictor.overflowed();
        self.crc = crc_samples(initial_crc, &self.planes, total, self.bits as usize / 8);
        if self.crc_matches() {
            if sensitive {
                self.wide = Some(true);
            }
        } else if sensitive {
            for (plane, saved) in self.planes.iter_mut().zip(&self.saved) {
                plane[..total].copy_from_slice(&saved[..total]);
            }
            for filter in self.filters.iter_mut().flatten() {
                filter.reset();
            }
            self.predictor.reset();
            self.predictor.set_wide(false);
            self.reconstruct(total);
            self.truncate(total);
            self.crc = crc_samples(initial_crc, &self.planes, total, self.bits as usize / 8);
            if self.crc_matches() {
                self.wide = Some(false);
            } else {
                self.predictor.set_wide(true);
            }
        }
        self.remaining = 0;
        self.corrupt = !self.crc_matches();
        Ok(total)
    }

    /// Valeurs résiduelles des blocs `offset..offset + count`.
    fn decode_values(&mut self, data: &[u8], offset: usize, count: usize) {
        if self.is_silent() {
            return;
        }
        let blocks = offset..offset + count;
        let modern = self.version >= 3990;
        if self.is_mono() {
            let plane = &mut self.planes[0][blocks];
            if modern {
                decode_values_with::<true>(&mut self.range, &mut self.rice, data, self.version, plane, None);
            } else {
                decode_values_with::<false>(&mut self.range, &mut self.rice, data, self.version, plane, None);
            }
        } else {
            let [y, x] = &mut self.planes[..] else { unreachable!() };
            let (y, x) = (&mut y[blocks.clone()], &mut x[blocks]);
            if modern {
                decode_values_with::<true>(&mut self.range, &mut self.rice, data, self.version, y, Some(x));
            } else {
                decode_values_with::<false>(&mut self.range, &mut self.rice, data, self.version, y, Some(x));
            }
        }
    }

    /// Filtres NN, prédicteur et recomposition des `count` premiers blocs.
    fn reconstruct(&mut self, count: usize) {
        if self.is_silent() {
            for plane in &mut self.planes {
                plane[..count].fill(0);
            }
            return;
        }
        let mono = self.is_mono();
        let decoded = if mono { 1 } else { 2 };
        for (plane, filters) in self.planes.iter_mut().zip(&mut self.filters).take(decoded) {
            for filter in filters.iter_mut() {
                filter.apply(&mut plane[..count]);
            }
        }
        if self.version >= 3950 {
            if mono {
                self.predictor.decode_mono(&mut self.planes[0][..count]);
            } else {
                let [y, x] = &mut self.planes[..] else { unreachable!() };
                self.predictor.decode_stereo(&mut y[..count], &mut x[..count]);
            }
        } else {
            for (plane, predictor) in self.planes.iter_mut().zip(&mut self.predictor_3930).take(decoded) {
                predictor.decode(&mut plane[..count]);
            }
        }
        if mono {
            self.copy_mono(count);
        } else {
            // Avant 3.95, le premier canal décodé est X.
            recombine(&mut self.planes, count, self.version < 3950);
        }
    }

    /// Ramène les échantillons à la résolution du fichier (troncature, comme l'écriture WAV).
    fn truncate(&mut self, count: usize) {
        let unused = 32 - self.bits;
        if unused > 0 {
            for plane in &mut self.planes {
                for value in &mut plane[..count] {
                    *value = (*value << unused) >> unused;
                }
            }
        }
    }

    fn crc_matches(&self) -> bool {
        let mut computed = !self.crc;
        if self.version > 3820 {
            computed >>= 1;
        }
        computed == self.stored_crc
    }

    /// Met à jour le CRC et le vérifie en fin de trame.
    fn finish(&mut self, count: usize) {
        self.crc = crc_samples(self.crc, &self.planes, count, self.bits as usize / 8);
        self.remaining -= count;
        self.corrupt = self.remaining == 0 && !self.crc_matches();
    }
}

/// Boucle de décodage des valeurs : Y (et X entrelacé en stéréo). L'état du décodeur est
/// recopié localement pour rester en registres (les écritures dans les plans ne peuvent pas
/// le modifier).
#[inline(never)]
fn decode_values_with<const MODERN: bool>(
    range: &mut ApeRangeDecoder,
    rice: &mut [ApeRice; 2],
    data: &[u8],
    version: u16,
    y: &mut [i32],
    x: Option<&mut [i32]>,
) {
    let mut decoder = *range;
    let [mut rice_y, mut rice_x] = *rice;
    let mut value = |rice: &mut ApeRice| {
        if MODERN {
            decoder.decode_value_3990(data, rice)
        } else {
            decoder.decode_value_3900(data, rice, version)
        }
    };
    match x {
        Some(x) => {
            for (y, x) in y.iter_mut().zip(x.iter_mut()) {
                *y = value(&mut rice_y);
                *x = value(&mut rice_x);
            }
        }
        None => {
            for y in y.iter_mut() {
                *y = value(&mut rice_y);
            }
        }
    }
    *range = decoder;
    *rice = [rice_y, rice_x];
}
