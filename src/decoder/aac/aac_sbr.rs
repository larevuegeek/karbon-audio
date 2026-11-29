//! Spectral Band Replication (ISO/IEC 14496-3, 4.6.18) d'un élément AAC (SCE, CPE ou LFE) :
//! lecture de l'extension SBR d'un élément FIL, puis rendu d'une trame : analyse QMF du cœur,
//! reconstruction de la bande haute, Parametric Stereo éventuel et synthèse QMF à la
//! fréquence double (ou à la fréquence du cœur en mode sous-échantillonné).
//!
//! Comportements alignés sur la référence (FFmpeg) : sans données SBR lisibles, ou avant le
//! premier en-tête, l'élément est seulement sur-échantillonné par le banc QMF (kx = 32) ; une
//! trame sans extension SBR après un en-tête coupe le SBR jusqu'à l'en-tête suivant.

use super::aac_ps::PsDecoder;
use super::aac_qmf::{Complex, QmfAnalysis, QmfSynthesis, QmfWork};
use super::aac_sbr_data::{SbrChannelData, SbrHeader, read_header};
use super::aac_sbr_freq::{FrequencyTables, SpectrumParams};
use super::aac_sbr_hf::{
    AdjustParams, HfState, HfWork, X_SLOTS, assemble, assemble_x, chirp, compute_gains, estimate_envelope, generate,
    inverse_filter, low_band, map_parameters,
};
use crate::decoder::bit_reader::BitReader;
use std::io;

/// Extension PS dans les données étendues SBR.
const EXTENSION_ID_PS: u32 = 2;

/// Mode de rendu HE-AAC, fixé à l'ouverture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SbrConfig {
    /// Fréquence SBR nominale : double de celle du cœur.
    pub rate: u32,
    /// Intervalles de temps SBR par trame : 16 (trame de 1024) ou 15 (960).
    pub time_slots: usize,
    /// Sortie à la fréquence du cœur (synthèse à 32 bandes).
    pub downsampled: bool,
}

impl SbrConfig {
    /// Échantillons de sortie par trame et par canal.
    pub(crate) fn output_frames(&self) -> usize {
        self.time_slots * if self.downsampled { 64 } else { 128 }
    }
}

/// Type de l'élément AAC porteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SbrElementKind {
    Single,
    Pair,
    Lfe,
}

struct SbrChannel {
    data: SbrChannelData,
    hf: HfState,
    analysis: QmfAnalysis,
    synthesis: QmfSynthesis,
    /// Sous-bandes d'analyse des deux dernières trames, alternées.
    w: [[[Complex; 32]; 32]; 2],
    /// Bande haute ajustée des deux dernières trames, alternées.
    y: [[[Complex; 64]; X_SLOTS]; 2],
    y_pos: usize,
}

impl SbrChannel {
    fn new(bands: usize) -> Box<Self> {
        Box::new(Self {
            data: SbrChannelData::default(),
            hf: HfState::new(),
            analysis: QmfAnalysis::new(),
            synthesis: QmfSynthesis::new(bands),
            w: [[[[0.0; 2]; 32]; 32]; 2],
            y: [[[[0.0; 2]; 64]; X_SLOTS]; 2],
            y_pos: 0,
        })
    }
}

pub(crate) struct SbrElement {
    config: SbrConfig,
    kind: SbrElementKind,
    header: SbrHeader,
    tables: Option<FrequencyTables>,
    /// Un en-tête valide a été lu : la bande haute est reconstruite.
    start: bool,
    /// Des données ont été lues pour la trame à rendre.
    ready: bool,
    /// Le dernier en-tête a modifié les tables de fréquences.
    reset: bool,
    /// kx et M de la trame précédente [0] et courante [1].
    kx: [usize; 2],
    m: [usize; 2],
    pushed: bool,
    coupling: bool,
    channels: Vec<Box<SbrChannel>>,
    /// Parametric Stereo : un élément mono rendu en stéréo.
    ps: Option<Box<PsDecoder>>,
    work: Box<HfWork>,
    x: Box<[[[Complex; 64]; X_SLOTS]; 2]>,
    qmf: QmfWork,
}

impl SbrElement {
    /// `parametric_stereo` : élément mono rendu sur deux canaux (HE-AAC v2).
    pub(crate) fn new(config: SbrConfig, kind: SbrElementKind, parametric_stereo: bool) -> Self {
        let bands = if config.downsampled { 32 } else { 64 };
        let outputs = if kind == SbrElementKind::Pair || parametric_stereo { 2 } else { 1 };
        let mut element = Self {
            config,
            kind,
            header: SbrHeader::default(),
            tables: None,
            start: false,
            ready: false,
            reset: false,
            kx: [32, 32],
            m: [0, 0],
            pushed: false,
            coupling: false,
            channels: (0..outputs).map(|_| SbrChannel::new(bands)).collect(),
            ps: parametric_stereo.then(PsDecoder::new),
            work: HfWork::new(),
            x: Box::new([[[[0.0; 2]; 64]; X_SLOTS]; 2]),
            qmf: QmfWork::new(),
        };
        element.turn_off();
        element
    }

    /// Canaux rendus : 2 pour une paire ou avec PS.
    pub(crate) fn outputs(&self) -> usize {
        self.channels.len()
    }

    /// Coupe la reconstruction : sur-échantillonnage seul jusqu'au prochain en-tête.
    fn turn_off(&mut self) {
        self.start = false;
        self.ready = false;
        self.kx[1] = 32;
        self.m[1] = 0;
        for channel in &mut self.channels {
            channel.data.e_a[1] = -1;
        }
        self.header.spectrum = SpectrumParams::UNSET;
    }

    /// État d'un élément neuf, sans allocation, après un déplacement : la bande haute
    /// reprend au prochain en-tête SBR, point d'accès où le codeur de référence (3GPP)
    /// impose un codage fréquentiel des enveloppes ; d'ici là, sur-échantillonnage seul.
    /// (FFmpeg garde l'état d'avant le déplacement : des enveloppes codées en différence de
    /// temps par rapport à une autre position peuvent alors produire des artefacts.)
    pub(crate) fn restart(&mut self) {
        self.header = SbrHeader::default();
        self.tables = None;
        self.ready = false;
        self.reset = false;
        self.pushed = false;
        self.coupling = false;
        self.kx = [32, 32];
        self.m = [0, 0];
        for channel in &mut self.channels {
            channel.data = SbrChannelData::default();
            channel.hf.clear();
            channel.analysis.reset();
            channel.synthesis.reset();
            for row in channel.w.iter_mut().flatten() {
                row.fill([0.0; 2]);
            }
            for row in channel.y.iter_mut().flatten() {
                row.fill([0.0; 2]);
            }
            channel.y_pos = 0;
        }
        if let Some(ps) = self.ps.as_mut() {
            ps.restart();
        }
        self.turn_off();
    }

    /// Lit l'extension SBR d'un élément FIL. `reader` est placé après le type d'extension ;
    /// `count` est la taille en octets de l'extension, type compris. Le lecteur n'est pas
    /// avancé : l'appelant saute l'extension entière.
    pub(crate) fn read_extension(&mut self, reader: &BitReader<'_>, count: usize, crc: bool) {
        let mut reader = reader.clone();
        let origin = reader.position();
        self.reset = false;
        self.kx[0] = self.kx[1];
        self.m[0] = self.m[1];
        self.pushed = true;
        if self.read_payload(&mut reader, crc).is_err() {
            self.turn_off();
        }
        let consumed = reader.position() - origin;
        let available = (count * 8).saturating_sub(4);
        let align = available.wrapping_sub(consumed) & 7;
        if (consumed + align + 4) >> 3 > count {
            self.turn_off();
        }
    }

    fn read_payload(&mut self, reader: &mut BitReader<'_>, crc: bool) -> io::Result<()> {
        if crc {
            reader.skip_bits(10)?; // bs_sbr_crc_bits, non vérifié comme la référence
        }
        if reader.read_bit()? {
            self.start = true;
            self.ready = false;
            let (spectrum, limiter) = read_header(reader, &mut self.header)?;
            if spectrum {
                self.reset = true;
            } else if limiter {
                let bands = self.header.limiter_bands;
                if let Some(tables) = self.tables.as_mut() {
                    tables.make_limiter(bands);
                }
            }
        }
        if self.reset {
            match FrequencyTables::new(&self.header.spectrum, self.config.rate, self.header.limiter_bands) {
                Some(tables) => {
    
                    self.kx[1] = tables.kx;
                    self.m[1] = tables.m;
                    for channel in &mut self.channels {
                        channel.hf.noise_index = 0;
                    }
                    self.tables = Some(tables);
                }
                None => self.turn_off(),
            }
        }
        if self.start {
            self.read_data(reader)?;
        }
        Ok(())
    }

    /// sbr_data() ; toute erreur coupe le SBR.
    fn read_data(&mut self, reader: &mut BitReader<'_>) -> io::Result<()> {
        self.ready = true;
        let Some(tables) = self.tables.as_ref() else {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        };
        let slots = self.config.time_slots as u8;
        let amp_res = self.header.amp_res;
        match self.kind {
            SbrElementKind::Single => {
                if reader.read_bit()? {
                    reader.skip_bits(4)?;
                }
                let data = &mut self.channels[0].data;
                data.read_grid(reader, amp_res, slots)?;
                data.read_dtdf(reader)?;
                data.read_invf(reader, tables.n_q)?;
                data.read_envelope(reader, tables, false)?;
                data.read_noise(reader, tables, false)?;
                data.add_harmonic_flag = reader.read_bit()?;
                if data.add_harmonic_flag {
                    data.read_sinusoids(reader, tables)?;
                }
            }
            SbrElementKind::Pair => {
                if reader.read_bit()? {
                    reader.skip_bits(8)?;
                }
                self.coupling = reader.read_bit()?;
                let (first, second) = self.channels.split_at_mut(1);
                let (left, right) = (&mut first[0].data, &mut second[0].data);
                if self.coupling {
                    left.read_grid(reader, amp_res, slots)?;
                    right.copy_grid(left);
                    left.read_dtdf(reader)?;
                    right.read_dtdf(reader)?;
                    left.read_invf(reader, tables.n_q)?;
                    right.invf[1] = right.invf[0];
                    right.invf[0] = left.invf[0];
                    left.read_envelope(reader, tables, false)?;
                    left.read_noise(reader, tables, false)?;
                    right.read_envelope(reader, tables, true)?;
                    right.read_noise(reader, tables, true)?;
                } else {
                    left.read_grid(reader, amp_res, slots)?;
                    right.read_grid(reader, amp_res, slots)?;
                    left.read_dtdf(reader)?;
                    right.read_dtdf(reader)?;
                    left.read_invf(reader, tables.n_q)?;
                    right.read_invf(reader, tables.n_q)?;
                    left.read_envelope(reader, tables, false)?;
                    right.read_envelope(reader, tables, false)?;
                    left.read_noise(reader, tables, false)?;
                    right.read_noise(reader, tables, false)?;
                }
                for data in [left, right] {
                    data.add_harmonic_flag = reader.read_bit()?;
                    if data.add_harmonic_flag {
                        data.read_sinusoids(reader, tables)?;
                    }
                }
            }
            SbrElementKind::Lfe => return Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
        if reader.read_bit()? {
            // bs_extended_data
            let mut size = reader.read_bits(4)? as usize;
            if size == 15 {
                size += reader.read_bits(8)? as usize;
            }
            let mut bits_left = 8 * size as isize;
            while bits_left > 7 {
                bits_left -= 2;
                let id = reader.read_bits(2)?;
                match self.ps.as_mut() {
                    Some(ps) if id == EXTENSION_ID_PS => {
                        bits_left -= ps.data.read(reader, bits_left as usize) as isize;
                    }
                    _ => {
                        reader.skip_bits(bits_left as usize)?;
                        bits_left = 0;
                    }
                }
            }
            if bits_left > 0 {
                reader.skip_bits(bits_left as usize)?;
            }
        }
        Ok(())
    }

    /// Énergies et planchers de bruit déquantifiés (4.6.18.3.5).
    fn dequantize(&mut self) {
        let Some(tables) = self.tables.as_ref() else { return };
        const ROOT: [f64; 2] = [1.0, std::f64::consts::SQRT_2];
        let power = |exponent: i32| 2f64.powi(exponent);
        // 2^(q / 2) pour la résolution de 1,5 dB, à partir de l'exposant entier et de √2.
        let half_step = |q: i32, offset: i32| power((q >> 1) + offset) * ROOT[(q & 1) as usize];
        if self.kind == SbrElementKind::Pair && self.coupling {
            let (first, second) = self.channels.split_at_mut(1);
            let (left, right) = (&mut first[0], &mut second[0]);
            let amp_res = left.data.amp_res;
            let pan = if amp_res { 12 } else { 24 };
            for e in 1..=left.data.num_env {
                for k in 0..tables.n[usize::from(left.data.freq_res[e])] {
                    let (q0, q1) = (left.data.env_q[e][k], right.data.env_q[e][k]);
                    let (mut temp1, temp2) = if amp_res {
                        (power(q0 + 7) as f32, power(pan - q1) as f32)
                    } else {
                        (half_step(q0, 7) as f32, half_step(pan - q1, 0) as f32)
                    };
                    if temp1 > 1e20 {
                        temp1 = 1.0;
                    }
                    let factor = temp1 / (1.0 + temp2);
                    left.hf.env[e][k] = factor;
                    right.hf.env[e][k] = factor * temp2;
                }
            }
            for e in 1..=left.data.num_noise {
                for k in 0..tables.n_q {
                    let temp1 = power(6 - left.data.noise_q[e][k] + 1) as f32;
                    let temp2 = power(12 - right.data.noise_q[e][k]) as f32;
                    let factor = temp1 / (1.0 + temp2);
                    left.hf.noise[e][k] = factor;
                    right.hf.noise[e][k] = factor * temp2;
                }
            }
            return;
        }
        let count = if self.kind == SbrElementKind::Pair { 2 } else { 1 };
        for channel in self.channels.iter_mut().take(count) {
            let data = &channel.data;
            for e in 1..=data.num_env {
                for k in 0..tables.n[usize::from(data.freq_res[e])] {
                    let q = data.env_q[e][k];
                    let mut value = if data.amp_res { power(q + 6) as f32 } else { half_step(q, 6) as f32 };
                    if value > 1e20 {
                        value = 1.0;
                    }
                    channel.hf.env[e][k] = value;
                }
            }
            for e in 1..=data.num_noise {
                for k in 0..tables.n_q {
                    channel.hf.noise[e][k] = power(6 - data.noise_q[e][k]) as f32;
                }
            }
        }
    }

    /// Rend une trame : `core` porte les échantillons du cœur (un par canal de l'élément),
    /// `output` reçoit `config.output_frames()` échantillons par canal rendu.
    pub(crate) fn render(&mut self, core: [&[f32]; 2], output: [&mut [f32]; 2]) {
        if self.start && !self.ready {
            self.turn_off();
        }
        if self.pushed {
            self.pushed = false;
        } else {
            self.kx[0] = self.kx[1];
            self.m[0] = self.m[1];
        }
        if self.start {
            self.dequantize();
            self.ready = false;
        }
        let slots = 2 * self.config.time_slots;
        let inputs = if self.kind == SbrElementKind::Pair { 2 } else { 1 };
        for ch in 0..inputs {
            let channel = &mut self.channels[ch];
            let current = channel.y_pos;
            channel.analysis.analyse(core[ch], &mut channel.w[current][..slots], &mut self.qmf);
            low_band(&mut self.work.x_low, &channel.w[current], &channel.w[1 - current], self.kx, slots);
            channel.y_pos ^= 1;
            let position = channel.y_pos;
            if self.start {
                if let Some(tables) = self.tables.as_ref() {
                    inverse_filter(&mut self.work, tables.k0);
                    chirp(&mut channel.hf, &channel.data, tables.n_q);
                    generate(&mut self.work, &channel.hf, &channel.data, tables);
                    if map_parameters(&mut self.work, &mut channel.hf, &channel.data, tables).is_ok() {
                        let params = AdjustParams {
                            tables,
                            limiter_gains: self.header.limiter_gains,
                            interpol_freq: self.header.interpol_freq,
                            smoothing_mode: self.header.smoothing_mode,
                            reset: self.reset,
                        };
                        estimate_envelope(&mut self.work, &channel.data, &params);
                        compute_gains(&mut self.work, &channel.data, &channel.hf, &params);
                        assemble(&mut channel.y[position], &self.work, &mut channel.hf, &channel.data, &params);
                    } else {
                        self.turn_off();
                    }
                }
            }
            let channel = &mut self.channels[ch];
            let old_end = usize::from(channel.data.t_env_old_end);
            let (previous, current) = (&channel.y[1 - position], &channel.y[position]);
            assemble_x(&mut self.x[ch], previous, current, &self.work.x_low, self.kx, self.m, old_end, slots);
        }
        let mut outputs = inputs;
        if let Some(ps) = self.ps.as_mut() {
            let (left, right) = self.x.split_at_mut(1);
            if ps.data.start {
                ps.apply(&mut left[0], &mut right[0], self.kx[1] + self.m[1]);
            } else {
                right[0] = left[0];
            }
            outputs = 2;
        }
        let bands = if self.config.downsampled { 32 } else { 64 };
        for (ch, target) in output.into_iter().enumerate().take(outputs) {
            let length = (slots * bands).min(target.len());
            self.channels[ch].synthesis.synthesize(&self.x[ch][..slots], &mut target[..length], &mut self.qmf);
        }
    }
}

#[cfg(test)]
#[path = "aac_sbr_tests.rs"]
mod tests;
