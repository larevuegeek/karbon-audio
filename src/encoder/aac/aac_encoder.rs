//! Encodeur AAC-LC en trames ADTS : un flux que lisent navigateurs, iOS et Android sans
//! conteneur, pour écouter avec peu de débit (réseau mobile).
//!
//! Par trame de 1024 échantillons :
//! 1. fenêtres : longue, ou huit courtes sur une attaque (contre le pré-écho), choisies avec
//!    une trame d'avance pour passer par les fenêtres de début et de fin ;
//! 2. MDCT, puis seuils de bruit par bande (modèle psychoacoustique) ;
//! 3. stéréo : bande par bande, milieu/côté (M/S) quand il coûte moins que gauche/droite ;
//! 4. quantification sous les seuils multipliés par un facteur de relâchement, ajusté
//!    pour tenir le débit moyen visé (réservoir de bits, trame ≤ 6144 bits par canal).
//!
//! Le flux commence par une trame de silence (1024 échantillons) : le délai propre à l'AAC.

use super::aac_analysis::{Analysis, FRAME, WindowSequence, has_attack};
use super::aac_channel::{ChannelCode, Layout, Prepared, code_channel, write_channel};
use super::aac_psychoacoustic::band_thresholds;
use crate::decoder::aac::aac_tables::{SAMPLE_RATES, band_tables};
use crate::util::bit_writer::BitWriter;
use std::io;

/// Bits au plus d'une trame, par canal (tampon du décodeur, ISO/IEC 14496-3, 4.5.3.2).
const MAX_CHANNEL_BITS: f64 = 6144.0;

/// En-tête ADTS sans CRC, en bits.
const ADTS_HEADER_BITS: u32 = 56;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacEncoderSettings {
    /// Une fréquence AAC (`supported_sample_rate`).
    pub sample_rate: u32,
    /// 1 ou 2.
    pub channels: u16,
    /// Débit moyen visé, en bits par seconde.
    pub bitrate: u32,
}

impl AacEncoderSettings {
    pub fn new(sample_rate: u32, channels: u16, bitrate: u32) -> Self {
        Self { sample_rate, channels, bitrate }
    }
}

/// Fréquence qu'un flux AAC peut porter (96 kHz à 7,35 kHz).
pub fn supported_sample_rate(sample_rate: u32) -> bool {
    SAMPLE_RATES.contains(&sample_rate)
}

pub struct AacEncoder {
    settings: AacEncoderSettings,
    channels: usize,
    rate_index: u32,
    long_bands: &'static [u16],
    short_bands: &'static [u16],
    max_sfb_long: usize,
    max_sfb_short: usize,
    analysis: Analysis,
    /// Par canal : la trame précédente, la courante, puis ce qui suit (anticipation).
    buffers: Vec<Vec<f32>>,
    sequence: WindowSequence,
    short_now: Option<bool>,
    input_frames: u64,
    encoded_frames: u64,
    finished: bool,
    // Régulation du débit.
    target_bits: f64,
    reservoir: f64,
    reservoir_max: f64,
    relax: f32,
    // Tampons réutilisés.
    spectra: Vec<Vec<f32>>,
    thresholds: Vec<Vec<f32>>,
    band_scratch: Vec<f32>,
    writer: BitWriter,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl AacEncoder {
    pub fn new(settings: AacEncoderSettings) -> io::Result<Self> {
        let AacEncoderSettings { sample_rate, channels, bitrate } = settings;
        let rate_index = SAMPLE_RATES
            .iter()
            .position(|&rate| rate == sample_rate)
            .ok_or_else(|| invalid("Fréquence non prise en charge par l'AAC"))? as u32;
        if !(1..=2).contains(&channels) {
            return Err(invalid("L'encodeur AAC prend un ou deux canaux"));
        }
        let channels = usize::from(channels);
        let frame_rate = f64::from(sample_rate) / FRAME as f64;
        let max_bitrate = (MAX_CHANNEL_BITS * channels as f64 * frame_rate * 0.9) as u32;
        if bitrate < 8_000 * channels as u32 || bitrate > max_bitrate {
            return Err(invalid("Débit AAC hors limites pour cette fréquence"));
        }

        let tables = band_tables(sample_rate, FRAME);
        // Bande passante selon le débit par canal : 10 kHz à 32 kbit/s, 20 kHz dès 96 kbit/s.
        let per_channel = f64::from(bitrate) / channels as f64;
        let cutoff = (6000.0 + 0.15 * per_channel).min(20_000.0).min(f64::from(sample_rate) / 2.0);
        let max_sfb = |bands: &[u16], window: usize| {
            let limit = (cutoff / (f64::from(sample_rate) / 2.0) * window as f64).ceil() as u16;
            bands[..bands.len() - 1].iter().take_while(|&&start| start < limit).count()
        };

        let target_bits = f64::from(bitrate) / frame_rate;
        let max_frame_bits = MAX_CHANNEL_BITS * channels as f64;
        Ok(Self {
            settings,
            channels,
            rate_index,
            long_bands: tables.long,
            short_bands: tables.short,
            max_sfb_long: max_sfb(tables.long, FRAME),
            max_sfb_short: max_sfb(tables.short, FRAME / 8),
            analysis: Analysis::new(),
            // La trame « précédente » de la première trame : du silence (délai AAC).
            buffers: vec![vec![0.0; FRAME]; channels],
            sequence: WindowSequence::OnlyLong,
            short_now: None,
            input_frames: 0,
            encoded_frames: 0,
            finished: false,
            target_bits,
            // Réservoir à moitié plein : le début du flux (souvent une attaque) a de la marge.
            reservoir: 0.5 * (max_frame_bits - target_bits).max(0.0),
            reservoir_max: (max_frame_bits - target_bits).max(0.0),
            relax: 0.1,
            spectra: vec![vec![0.0; FRAME]; channels],
            thresholds: vec![Vec::new(); channels],
            band_scratch: Vec::new(),
            writer: BitWriter::with_capacity(6144 / 8 * channels),
        })
    }

    pub fn settings(&self) -> AacEncoderSettings {
        self.settings
    }

    /// Ajoute des échantillons (plans par canal, flottants de -1 à 1) et écrit les trames
    /// ADTS complètes dans `output`.
    pub fn write(&mut self, planes: &[&[f32]], output: &mut Vec<u8>) -> io::Result<()> {
        if self.finished {
            return Err(invalid("Encodeur AAC déjà terminé"));
        }
        if planes.len() != self.channels {
            return Err(invalid("Nombre de canaux incohérent"));
        }
        let frames = planes[0].len();
        for (buffer, plane) in self.buffers.iter_mut().zip(planes) {
            buffer.extend_from_slice(&plane[..frames]);
        }
        self.input_frames += frames as u64;
        while self.buffers[0].len() >= 3 * FRAME {
            self.encode_frame(output);
        }
        Ok(())
    }

    /// Termine le flux : la dernière trame partielle, complétée de silence, et celle qui
    /// achève son recouvrement.
    pub fn finish(&mut self, output: &mut Vec<u8>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let needed = self.input_frames.div_ceil(FRAME as u64) + 1;
        while self.encoded_frames < needed {
            for buffer in &mut self.buffers {
                if buffer.len() < 3 * FRAME {
                    buffer.resize(3 * FRAME, 0.0);
                }
            }
            self.encode_frame(output);
        }
    }

    fn attack(&self, offset: usize) -> bool {
        self.buffers.iter().any(|buffer| has_attack(&buffer[offset..offset + 2 * FRAME]))
    }

    fn layout(&self, sequence: WindowSequence) -> Layout {
        if sequence.is_short() {
            Layout { sequence, windows: 8, window_length: FRAME / 8, bands: self.short_bands, max_sfb: self.max_sfb_short }
        } else {
            Layout { sequence, windows: 1, window_length: FRAME, bands: self.long_bands, max_sfb: self.max_sfb_long }
        }
    }

    fn encode_frame(&mut self, output: &mut Vec<u8>) {
        // Fenêtres : la trame courante, et la suivante pour préparer une fenêtre de début.
        let short_next = self.attack(FRAME);
        let short_now = self.short_now.take().unwrap_or_else(|| self.attack(0));
        let sequence = self.sequence.next(short_now, short_next);
        self.sequence = sequence;
        self.short_now = Some(short_next);
        let layout = self.layout(sequence);

        for channel in 0..self.channels {
            self.analysis.transform(sequence, &self.buffers[channel][..2 * FRAME], &mut self.spectra[channel]);
            let thresholds = &mut self.thresholds[channel];
            thresholds.clear();
            for window in 0..layout.windows {
                let spectrum = &self.spectra[channel][window * layout.window_length..(window + 1) * layout.window_length];
                band_thresholds(spectrum, layout.bands, layout.max_sfb, self.settings.sample_rate, &mut self.band_scratch);
                thresholds.extend_from_slice(&self.band_scratch);
            }
        }

        let mid_side = if self.channels == 2 { self.mid_side(&layout) } else { Vec::new() };
        let prepared: Vec<Prepared> = self.spectra.iter().map(|spectrum| Prepared::new(spectrum)).collect();

        // Relâchement des seuils jusqu'à tenir dans les bits permis.
        let max_frame_bits = MAX_CHANNEL_BITS * self.channels as f64;
        let allowed = (self.target_bits + self.reservoir).min(max_frame_bits);
        let mut relax = self.relax;
        let (codes, bits) = loop {
            let codes: Vec<ChannelCode> = prepared
                .iter()
                .zip(&self.thresholds)
                .map(|(prepared, thresholds)| code_channel(prepared, thresholds, relax, &layout))
                .collect();
            let bits = self.frame_bits(&layout, &mid_side, &codes);
            if f64::from(bits) <= allowed || relax > 1e12 {
                break (codes, bits);
            }
            relax *= 1.35;
        };

        // Réservoir, puis relâchement de la trame suivante : vers le débit visé.
        let used = f64::from(bits);
        self.reservoir = (self.reservoir + self.target_bits - used).clamp(0.0, self.reservoir_max);
        let ratio = used / self.target_bits;
        let mut factor = if ratio > 1.0 { 1.0 + 0.4 * (ratio - 1.0).min(1.0) } else { 1.0 - 0.25 * (1.0 - ratio).min(1.0) };
        if self.reservoir_max > 0.0 {
            let fill = self.reservoir / self.reservoir_max;
            if fill > 0.75 {
                factor *= 0.9;
            } else if fill < 0.25 {
                factor *= 1.1;
            }
        }
        self.relax = (f64::from(relax) * factor).clamp(1e-4, 1e12) as f32;

        self.write_frame(output, &layout, &mid_side, &codes, bits);
        self.encoded_frames += 1;
        for buffer in &mut self.buffers {
            buffer.drain(..FRAME);
        }
    }

    /// Bande par bande, milieu/côté quand son entropie perceptive est moindre ; les spectres
    /// et seuils des bandes choisies sont convertis sur place.
    fn mid_side(&mut self, layout: &Layout) -> Vec<bool> {
        let (left, right) = self.spectra.split_at_mut(1);
        let (left, right) = (&mut left[0], &mut right[0]);
        let (left_thresholds, right_thresholds) = self.thresholds.split_at_mut(1);
        let (left_thresholds, right_thresholds) = (&mut left_thresholds[0], &mut right_thresholds[0]);
        let entropy = |energy: f32, threshold: f32| (1.0 + energy / threshold.max(1e-9)).log2();

        (0..layout.band_count())
            .map(|index| {
                let range = layout.range(index / layout.max_sfb, index % layout.max_sfb);
                let (mut left_energy, mut right_energy, mut mid_energy, mut side_energy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for (&l, &r) in left[range.clone()].iter().zip(&right[range.clone()]) {
                    left_energy += l * l;
                    right_energy += r * r;
                    mid_energy += (0.5 * (l + r)).powi(2);
                    side_energy += (0.5 * (l - r)).powi(2);
                }
                let threshold = left_thresholds[index].min(right_thresholds[index]);
                let separate = entropy(left_energy, left_thresholds[index]) + entropy(right_energy, right_thresholds[index]);
                let joint = entropy(mid_energy, threshold) + entropy(side_energy, threshold);
                if joint >= separate {
                    return false;
                }
                for (l, r) in left[range.clone()].iter_mut().zip(&mut right[range]) {
                    (*l, *r) = (0.5 * (*l + *r), 0.5 * (*l - *r));
                }
                left_thresholds[index] = threshold;
                right_thresholds[index] = threshold;
                true
            })
            .collect()
    }

    fn element_bits(&self, layout: &Layout, mid_side: &[bool]) -> u32 {
        if self.channels == 1 {
            3 + 4 + layout.info_bits()
        } else {
            let mask = if mid_side.iter().any(|&used| used) { layout.band_count() as u32 } else { 0 };
            3 + 4 + 1 + layout.info_bits() + 2 + mask
        }
    }

    fn frame_bits(&self, layout: &Layout, mid_side: &[bool], codes: &[ChannelCode]) -> u32 {
        ADTS_HEADER_BITS + self.element_bits(layout, mid_side) + codes.iter().map(|code| code.bits).sum::<u32>() + 3
    }

    fn write_frame(&mut self, output: &mut Vec<u8>, layout: &Layout, mid_side: &[bool], codes: &[ChannelCode], bits: u32) {
        let bytes = bits.div_ceil(8);
        let writer = &mut self.writer;
        writer.clear();

        // En-tête ADTS (ISO/IEC 14496-3, 1.A.2.2), sans CRC.
        writer.write(0xFFF, 12);
        writer.write(0, 1); // MPEG-4
        writer.write(0, 2); // layer
        writer.write(1, 1); // protection_absent
        writer.write(1, 2); // profil : AAC LC (type d'objet 2, moins 1)
        writer.write(self.rate_index, 4);
        writer.write(0, 1); // private_bit
        writer.write(self.channels as u32, 3);
        writer.write(0, 4); // original, home, copyright
        writer.write(bytes, 13);
        writer.write(0x7FF, 11); // débit variable
        writer.write(0, 2); // un bloc de données par trame

        if self.channels == 1 {
            writer.write(0, 3); // SCE
            writer.write(0, 4);
            write_channel(writer, &codes[0], layout, true);
        } else {
            writer.write(1, 3); // CPE
            writer.write(0, 4);
            writer.write(1, 1); // common_window
            layout.write_info(writer);
            if mid_side.iter().any(|&used| used) {
                writer.write(1, 2);
                for &used in mid_side {
                    writer.write(u32::from(used), 1);
                }
            } else {
                writer.write(0, 2);
            }
            write_channel(writer, &codes[0], layout, false);
            write_channel(writer, &codes[1], layout, false);
        }
        writer.write(7, 3); // END
        debug_assert_eq!(writer.bit_len(), bits as usize, "bits comptés et écrits diffèrent");
        writer.align_and_flush();
        output.extend_from_slice(writer.bytes());
    }
}
