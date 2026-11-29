//! DTS Express : composante LBR (Low Bit Rate) du sous-flux d'extension (ETSI TS 102 114
//! V1.6.1, clause 9). En-tête LBR (initialisation du décodeur ou synchronisation seule), chunk
//! de trame et chunks enfants (LFE, tonals, grilles et échantillons des résidus), puis rendu :
//! composantes tonales synthétisées dans le domaine spectral, résidus en sous-bandes
//! (prédiction, stéréo, bruit de remplissage), banc hybride et MDCT inverse à fenêtre longue.
//! Comme le décodeur de référence, cinq canaux au plus (et le LFE) sont rendus, sans downmix
//! multicanal, à 48 kHz au plus ; un chunk illisible est abandonné sans invalider la trame.

use super::dts_crc::{CrcCheck, CrcKind, lbr_checksum_valid};
use super::dts_exss::count_mask_channels;
use super::dts_lbr_bits::LbrBits;
use super::dts_lbr_imdct::LbrImdct;
use super::dts_lbr_tables::{AVG_G3_FREQS, FREQ_RANGES, LONG_WINDOW, SAMPLE_RATES};
use super::dts_speakers::{SPEAKER_C, SPEAKER_L, SPEAKER_LFE1, SPEAKER_LS, SPEAKER_R, SPEAKER_RS};
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(super) const LBR_SYNC: u32 = 0x0A80_1921;
const HEADER_SYNC_ONLY: u8 = 1;
const HEADER_DECODER_INIT: u8 = 2;

/// Canaux décodés au plus, canaux annoncés au plus, sous-bandes, composantes tonales.
pub(super) const CHANNELS: usize = 6;
pub(super) const CHANNELS_TOTAL: usize = 32;
pub(super) const SUBBANDS: usize = 32;
pub(super) const TONES: usize = 512;
/// Échantillons par sous-bande et par trame, historique conservé avant la trame.
pub(super) const TIME_SAMPLES: usize = 128;
pub(super) const TIME_HISTORY: usize = 8;
/// Place d'un couple (canal, sous-bande) : historique, trame, marge des blocs débordants.
pub(super) const TS_STRIDE: usize = TIME_SAMPLES + 2 * TIME_HISTORY;
/// Amplitude quantifiée la plus forte (au-delà : silence).
pub(super) const AMP_MAX: u32 = 56;

/// Indicateurs d'initialisation (tableaux 9-5 à 9-7).
pub(super) const FLAG_LFE_PRESENT: u8 = 0x02;
const FLAG_BAND_LIMIT_MASK: u8 = 0x1C;
const FLAG_BAND_LIMIT_NONE: u8 = 0x14;
const FLAG_BAND_LIMIT_1_2: u8 = 0x08;
const FLAG_BAND_LIMIT_1_4: u8 = 0x10;
const FLAG_DMIX_STEREO: u8 = 0x20;
const FLAG_DMIX_MULTI_CH: u8 = 0x40;

/// Identifiants des chunks (tableau 9-8).
const CHUNK_FRAME: u8 = 0x04;
const CHUNK_FRAME_NO_CSUM: u8 = 0x06;
const CHUNK_LFE: u8 = 0x0A;
pub(super) const CHUNK_SCF: u8 = 0x0E;
pub(super) const CHUNK_TONAL: u8 = 0x10;
const CHUNK_TONAL_GRP_1: u8 = 0x11;
const CHUNK_TONAL_GRP_5: u8 = 0x15;
pub(super) const CHUNK_TONAL_SCF: u8 = 0x16;
const CHUNK_TONAL_SCF_GRP_1: u8 = 0x17;
const CHUNK_TONAL_SCF_GRP_5: u8 = 0x1B;
const CHUNK_RES_GRID_LR: u8 = 0x30;
const CHUNK_RES_GRID_HR: u8 = 0x40;
const CHUNK_RES_TS_1: u8 = 0x50;
const CHUNK_RES_TS_2: u8 = 0x60;

/// Masque de l'EXSS : paire avant, paire arrière, LFE.
const PAIR_LR: u32 = 0x0002;
const PAIR_LFE1: u32 = 0x0008;

/// Composante tonale : raie spectrale, écart à la fréquence centrale, rotation de phase,
/// amplitude et phase par canal.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Tone {
    pub x_freq: u8,
    pub f_delt: u8,
    pub ph_rot: u8,
    pub amp: [u8; CHANNELS],
    pub phs: [u8; CHANNELS],
}

/// Position d'un chunk enfant dans la composante LBR (longueur nulle : absent).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Chunk {
    pub id: u8,
    pub start: usize,
    pub len: usize,
}

#[derive(Default)]
struct FrameChunks {
    lfe: Chunk,
    tonal: Chunk,
    tonal_grp: [Chunk; 5],
    grid1: [Chunk; CHANNELS / 2],
    hr_grid: [Chunk; CHANNELS / 2],
    ts1: [Chunk; CHANNELS / 2],
    ts2: [Chunk; CHANNELS / 2],
}

/// Lecture d'octets bornée : au-delà de la fin, zéro et position à la fin.
struct Bytes<'a> {
    data: &'a [u8],
    position: usize,
    end: usize,
}

impl Bytes<'_> {
    fn take(&mut self, count: usize) -> Option<&[u8]> {
        if self.end - self.position < count {
            self.position = self.end;
            return None;
        }
        let bytes = &self.data[self.position..self.position + count];
        self.position += count;
        Some(bytes)
    }
    fn u8(&mut self) -> u32 {
        self.take(1).map_or(0, |bytes| u32::from(bytes[0]))
    }
    fn be16(&mut self) -> u32 {
        self.take(2)
            .map_or(0, |b| u32::from(u16::from_be_bytes([b[0], b[1]])))
    }
    fn le16(&mut self) -> u32 {
        self.take(2)
            .map_or(0, |b| u32::from(u16::from_le_bytes([b[0], b[1]])))
    }
    fn be32(&mut self) -> u32 {
        self.take(4)
            .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn left(&self) -> usize {
        self.end - self.position
    }
    fn skip(&mut self, count: usize) {
        self.position += count.min(self.left());
    }
    /// En-tête de chunk (tableau 9-9) : identifiant et longueur bornée au reste.
    fn chunk_header(&mut self) -> (u8, usize) {
        let id = self.u8() as u8;
        let len = if id & 0x80 != 0 {
            self.be16()
        } else {
            self.u8()
        } as usize;
        (id, len.min(self.left()))
    }
}

pub(super) struct LbrDecoder {
    /// Fréquence des échantillons LBR (0 : décodeur non initialisé).
    pub sample_rate: u32,
    pub ch_mask: u32,
    pub flags: u8,
    bit_rate_orig: i32,
    bit_rate_scaled: i32,
    pub nchannels: usize,
    pub nchannels_total: usize,
    pub freq_range: usize,
    band_limit: usize,
    pub limited_rate: i32,
    pub limited_range: usize,
    res_profile: usize,
    pub nsubbands: usize,
    pub g3_avg_only_start_sb: usize,
    pub min_mono_subband: usize,
    pub max_mono_subband: usize,
    /// Cinq bits de poids faible du numéro de trame, état du générateur de bruit.
    pub framenum: u32,
    pub rand: u32,

    pub quant_levels: [[u8; SUBBANDS]; CHANNELS / 2],
    pub sb_indices: [u8; SUBBANDS],
    pub sec_ch_sbms: [[u8; SUBBANDS]; CHANNELS / 2],
    pub sec_ch_lrms: [[u8; SUBBANDS]; CHANNELS / 2],
    pub ch_pres: [u32; CHANNELS],
    pub grid_1_scf: [[[u8; 8]; 12]; CHANNELS],
    pub grid_2_scf: [[[u8; 64]; 3]; CHANNELS],
    pub grid_3_avg: [[i8; SUBBANDS - 4]; CHANNELS],
    pub grid_3_scf: [[[i8; 8]; SUBBANDS - 4]; CHANNELS],
    pub grid_3_pres: [u32; CHANNELS],
    pub high_res_scf: [[[u8; 8]; SUBBANDS]; CHANNELS],
    pub part_stereo: [[[u8; 5]; SUBBANDS / 4]; CHANNELS],
    pub part_stereo_pres: u8,
    pub lpc_coeff: [[[[[f32; 8]; 2]; 3]; CHANNELS]; 2],
    pub sb_scf: [f32; SUBBANDS],
    /// Échantillons des sous-bandes, `TS_STRIDE` par (canal, sous-bande).
    pub time_samples: Vec<f32>,

    pub window: [f32; SUBBANDS * 4],
    pub lfe_data: [f32; 64],
    pub lfe_history: [[f32; 2]; 5],
    pub lfe_scale: f32,

    pub tonal_scf: [u8; 6],
    pub tonal_bounds: [[[u16; 2]; 32]; 5],
    pub tones: Vec<Tone>,
    pub ntones: usize,

    pub history: [[f32; SUBBANDS * 4]; CHANNELS],
    pub imdct: Option<LbrImdct>,
    /// Somme de contrôle du chunk de trame.
    pub crc: CrcCheck,
}

impl LbrDecoder {
    pub(super) fn new() -> Self {
        Self {
            sample_rate: 0,
            ch_mask: 0,
            flags: 0,
            bit_rate_orig: 0,
            bit_rate_scaled: 0,
            nchannels: 0,
            nchannels_total: 0,
            freq_range: 0,
            band_limit: 0,
            limited_rate: 0,
            limited_range: 0,
            res_profile: 0,
            nsubbands: 0,
            g3_avg_only_start_sb: 0,
            min_mono_subband: 0,
            max_mono_subband: 0,
            framenum: 0,
            rand: 1,
            quant_levels: [[0; SUBBANDS]; CHANNELS / 2],
            sb_indices: [0; SUBBANDS],
            sec_ch_sbms: [[0; SUBBANDS]; CHANNELS / 2],
            sec_ch_lrms: [[0; SUBBANDS]; CHANNELS / 2],
            ch_pres: [0; CHANNELS],
            grid_1_scf: [[[0; 8]; 12]; CHANNELS],
            grid_2_scf: [[[0; 64]; 3]; CHANNELS],
            grid_3_avg: [[0; SUBBANDS - 4]; CHANNELS],
            grid_3_scf: [[[0; 8]; SUBBANDS - 4]; CHANNELS],
            grid_3_pres: [0; CHANNELS],
            high_res_scf: [[[0; 8]; SUBBANDS]; CHANNELS],
            part_stereo: [[[16; 5]; SUBBANDS / 4]; CHANNELS],
            part_stereo_pres: 0,
            lpc_coeff: [[[[[0.0; 8]; 2]; 3]; CHANNELS]; 2],
            sb_scf: [0.0; SUBBANDS],
            time_samples: vec![0.0; CHANNELS * SUBBANDS * TS_STRIDE],
            window: [0.0; SUBBANDS * 4],
            lfe_data: [0.0; 64],
            lfe_history: [[0.0; 2]; 5],
            lfe_scale: 0.0,
            tonal_scf: [0; 6],
            tonal_bounds: [[[0; 2]; 32]; 5],
            tones: vec![Tone::default(); TONES],
            ntones: 0,
            history: [[0.0; SUBBANDS * 4]; CHANNELS],
            imdct: None,
            crc: CrcCheck::default(),
        }
    }

    /// Décodeur neuf (début du flux).
    pub(super) fn restart(&mut self) {
        *self = Self::new();
    }

    /// Oublie l'historique (déplacement) ; l'initialisation et le générateur de bruit restent.
    pub(super) fn flush(&mut self) {
        if self.sample_rate == 0 {
            return;
        }
        self.part_stereo = [[[16; 5]; SUBBANDS / 4]; CHANNELS];
        self.lpc_coeff = [[[[[0.0; 8]; 2]; 3]; CHANNELS]; 2];
        self.history = [[0.0; SUBBANDS * 4]; CHANNELS];
        self.tonal_bounds = [[[0; 2]; 32]; 5];
        self.lfe_history = [[0.0; 2]; 5];
        self.framenum = 0;
        self.ntones = 0;
        for ch in 0..self.nchannels {
            for sb in 0..self.nsubbands {
                let base = ts_base(ch, sb) - TIME_HISTORY;
                self.time_samples[base..base + TIME_HISTORY].fill(0.0);
            }
        }
    }

    /// Échantillons rendus par trame.
    pub(super) fn frame_samples(&self) -> usize {
        1024 << self.freq_range
    }

    pub(super) fn has_lfe(&self) -> bool {
        self.flags & FLAG_LFE_PRESENT != 0
    }

    /// Haut-parleurs rendus, canal décodé par canal décodé (paires d'abord, centre ensuite),
    /// puis le LFE.
    pub(super) fn speakers(&self) -> ([usize; CHANNELS], usize) {
        let mut speakers = [0; CHANNELS];
        let mut count = 0;
        let mut push = |speaker: usize| {
            speakers[count] = speaker;
            count += 1;
        };
        if self.ch_mask & 2 != 0 {
            push(SPEAKER_L);
            push(SPEAKER_R);
        }
        if self.ch_mask & 4 != 0 {
            push(SPEAKER_LS);
            push(SPEAKER_RS);
        }
        if self.ch_mask & 1 != 0 {
            push(SPEAKER_C);
        }
        if self.has_lfe() {
            push(SPEAKER_LFE1);
        }
        (speakers, count)
    }

    /// Canaux pleine bande rendus.
    pub(super) fn output_channels(&self) -> usize {
        let mask = self.ch_mask;
        ((mask & 1) + 2 * ((mask >> 1) & 1) + 2 * ((mask >> 2) & 1)) as usize
    }

    /// Analyse la composante LBR : `data` commence à sa synchronisation (les octets qui suivent
    /// la composante restent lisibles, comme dans le paquet), `size` est sa taille.
    pub(super) fn parse(&mut self, data: &[u8], size: usize) -> io::Result<()> {
        let mut bytes = Bytes {
            data,
            position: 0,
            end: size.min(data.len()),
        };
        if bytes.be32() != LBR_SYNC {
            return Err(invalid_data("Synchronisation LBR absente"));
        }
        match bytes.u8() as u8 {
            HEADER_SYNC_ONLY => {
                if self.sample_rate == 0 {
                    return Err(invalid_data("Décodeur LBR non initialisé"));
                }
            }
            HEADER_DECODER_INIT => {
                if let Err(error) = self.parse_decoder_init(&mut bytes) {
                    self.sample_rate = 0;
                    return Err(error);
                }
            }
            _ => return Err(invalid_data("Type d'en-tête LBR inconnu")),
        }
        // Chunk de trame (clause 9.5), éventuellement tronqué.
        let chunk_start = bytes.position;
        let (id, len) = bytes.chunk_header();
        bytes.end = bytes.position + len;
        match id & 0x7F {
            CHUNK_FRAME => {
                // Somme des octets de l'en-tête du chunk et des données après la somme.
                let header_end = bytes.position;
                let stored = bytes.be16() as u16;
                if self.crc.wanted(CrcKind::LbrFrame) {
                    let valid = lbr_checksum_valid(
                        &data[chunk_start..header_end],
                        stored,
                        &data[bytes.position..bytes.end],
                    );
                    if !self.crc.accept(CrcKind::LbrFrame, valid) {
                        return Err(invalid_data("Somme de contrôle LBR invalide"));
                    }
                }
            }
            CHUNK_FRAME_NO_CSUM => {}
            _ => return Err(invalid_data("Chunk de trame LBR inconnu")),
        }
        self.clear_frame();
        let mut chunks = FrameChunks::default();
        while bytes.left() > 0 {
            let (id, len) = bytes.chunk_header();
            let id = id & 0x7F;
            let chunk = Chunk {
                id,
                start: bytes.position,
                len,
            };
            match id {
                CHUNK_LFE => chunks.lfe = chunk,
                CHUNK_SCF | CHUNK_TONAL | CHUNK_TONAL_SCF => chunks.tonal = chunk,
                CHUNK_TONAL_GRP_1..=CHUNK_TONAL_GRP_5 => {
                    let group = usize::from(CHUNK_TONAL_GRP_5 - id);
                    chunks.tonal_grp[group] = Chunk {
                        id: group as u8,
                        ..chunk
                    };
                }
                CHUNK_TONAL_SCF_GRP_1..=CHUNK_TONAL_SCF_GRP_5 => {
                    let group = usize::from(CHUNK_TONAL_SCF_GRP_5 - id);
                    chunks.tonal_grp[group] = Chunk {
                        id: group as u8,
                        ..chunk
                    };
                }
                _ if (CHUNK_RES_GRID_LR..CHUNK_RES_GRID_LR + 3).contains(&id) => {
                    chunks.grid1[usize::from(id - CHUNK_RES_GRID_LR)] = chunk;
                }
                _ if (CHUNK_RES_GRID_HR..CHUNK_RES_GRID_HR + 3).contains(&id) => {
                    chunks.hr_grid[usize::from(id - CHUNK_RES_GRID_HR)] = chunk;
                }
                _ if (CHUNK_RES_TS_1..CHUNK_RES_TS_1 + 3).contains(&id) => {
                    chunks.ts1[usize::from(id - CHUNK_RES_TS_1)] = chunk;
                }
                _ if (CHUNK_RES_TS_2..CHUNK_RES_TS_2 + 3).contains(&id) => {
                    chunks.ts2[usize::from(id - CHUNK_RES_TS_2)] = chunk;
                }
                _ => {}
            }
            bytes.skip(len);
        }
        // Chunks lus dans l'ordre de la référence ; un chunk illisible est ignoré.
        let reader = |chunk: &Chunk| LbrBits::new(&data[chunk.start..], chunk.len);
        if chunks.lfe.len > 0 && self.has_lfe() {
            let _ = self.parse_lfe(&mut reader(&chunks.lfe), chunks.lfe.len);
        }
        if chunks.tonal.len > 0 {
            let _ = self.parse_tonal_chunk(&mut reader(&chunks.tonal), chunks.tonal.id);
        }
        for chunk in &chunks.tonal_grp {
            if chunk.len > 0 {
                let _ = self.parse_tonal(&mut reader(chunk), usize::from(chunk.id));
            }
        }
        for pair in 0..self.nchannels.div_ceil(2) {
            let ch1 = pair * 2;
            let ch2 = (ch1 + 1).min(self.nchannels - 1);
            let (grid1, hr_grid) = (chunks.grid1[pair], chunks.hr_grid[pair]);
            if grid1.len > 0
                && self
                    .parse_grid_1_chunk(&mut reader(&grid1), ch1, ch2)
                    .is_err()
            {
                continue;
            }
            if hr_grid.len > 0
                && self
                    .parse_high_res_grid(&mut reader(&hr_grid), ch1, ch2)
                    .is_err()
            {
                continue;
            }
            // Les échantillons dépendent des deux grilles ; la seconde partie, de la première.
            let (ts1, ts2) = (chunks.ts1[pair], chunks.ts2[pair]);
            if grid1.len == 0 || hr_grid.len == 0 || ts1.len == 0 {
                continue;
            }
            if self.parse_ts1_chunk(&mut reader(&ts1), ch1, ch2).is_err() {
                continue;
            }
            if ts2.len > 0 {
                let _ = self.parse_ts2_chunk(&mut reader(&ts2), ch1, ch2);
            }
        }
        Ok(())
    }

    /// En-tête d'initialisation (tableau 9-1).
    fn parse_decoder_init(&mut self, bytes: &mut Bytes) -> io::Result<()> {
        let old_rate = self.sample_rate;
        let old_band_limit = self.band_limit;
        let old_nchannels = self.nchannels;
        let sr_code = bytes.u8() as usize;
        let Some(&rate) = SAMPLE_RATES.get(sr_code) else {
            return Err(invalid_data("Fréquence LBR invalide"));
        };
        if rate > 48_000 {
            return Err(unsupported("Fréquence LBR au-delà de 48 kHz"));
        }
        self.sample_rate = rate;
        self.ch_mask = bytes.le16();
        if self.ch_mask & 0x7 == 0 {
            return Err(unsupported("Masque de canaux LBR sans canal principal"));
        }
        let version = bytes.le16();
        if version & 0xFF00 != 0x0800 {
            return Err(unsupported("Version LBR non prise en charge"));
        }
        self.flags = bytes.u8() as u8;
        if self.flags & FLAG_DMIX_MULTI_CH != 0 {
            return Err(unsupported("Downmix multicanal LBR"));
        }
        // LFE interpolé seulement à 48 kHz, comme la référence.
        if self.has_lfe() && self.sample_rate != 48_000 {
            self.flags &= !FLAG_LFE_PRESENT;
        }
        let high = bytes.u8();
        self.bit_rate_orig = (bytes.le16() | ((high & 0x0F) << 16)) as i32;
        self.bit_rate_scaled = (bytes.le16() | ((high & 0xF0) << 12)) as i32;
        self.nchannels_total = count_mask_channels(self.ch_mask & !PAIR_LFE1);
        self.nchannels = self.nchannels_total.min(CHANNELS);
        self.band_limit = match self.flags & FLAG_BAND_LIMIT_MASK {
            FLAG_BAND_LIMIT_NONE => 0,
            FLAG_BAND_LIMIT_1_2 => 1,
            FLAG_BAND_LIMIT_1_4 => 2,
            _ => return Err(unsupported("Limitation de bande LBR non prise en charge")),
        };
        self.freq_range = usize::from(FREQ_RANGES[sr_code]);
        let total = self.nchannels_total as i32 + 2;
        self.res_profile = if self.bit_rate_orig >= 44_000 * total {
            2
        } else if self.bit_rate_orig >= 25_000 * total {
            1
        } else {
            0
        };
        self.limited_rate = (self.sample_rate >> self.band_limit) as i32;
        let Some(limited_range) = self.freq_range.checked_sub(self.band_limit) else {
            return Err(invalid_data("Limitation de bande LBR incompatible"));
        };
        self.limited_range = limited_range;
        self.nsubbands = 8 << self.limited_range;
        let nyquist = (self.limited_rate / 2) as usize;
        let subbands =
            |frequency: usize| (self.nsubbands * frequency / nyquist).min(self.nsubbands);
        self.g3_avg_only_start_sb = subbands(usize::from(AVG_G3_FREQS[self.res_profile]));
        self.min_mono_subband = subbands(2000);
        self.max_mono_subband = subbands(14_000);
        if old_rate != self.sample_rate || old_band_limit != self.band_limit {
            self.init_sample_rate();
        }
        if self.flags & FLAG_DMIX_STEREO != 0 {
            if self.nchannels_total < 3 || self.nchannels_total > CHANNELS_TOTAL - 2 {
                return Err(invalid_data("Downmix stéréo LBR incohérent"));
            }
            // Paire du downmix stéréo incorporé, décodée seule.
            self.nchannels_total += 2;
            self.nchannels = 2;
            self.ch_mask = PAIR_LR;
            self.flags &= !FLAG_LFE_PRESENT;
        }
        if old_rate != self.sample_rate
            || old_band_limit != self.band_limit
            || old_nchannels != self.nchannels
        {
            self.flush();
        }
        Ok(())
    }

    /// Banc de synthèse et facteurs du bruit de remplissage pour la fréquence courante.
    fn init_sample_rate(&mut self) {
        let scale = (-1.0 / f64::from(1 << 17)) * f64::from(1 << (2 - self.limited_range)).sqrt();
        // Sortie de l'IMDCT de la référence : signe opposé à la définition usuelle.
        self.imdct = Some(LbrImdct::new(1 << (self.freq_range + 5), -(scale as f32)));
        for i in 0..32 << self.freq_range {
            self.window[i] = LONG_WINDOW[i << (2 - self.freq_range)];
        }
        let per_channel = self.bit_rate_scaled / self.nchannels_total.max(1) as i32;
        let mut scale = if per_channel < 14_000 {
            0.85
        } else if per_channel < 32_000 {
            f64::from(per_channel - 14_000) * (1.0 / 120_000.0) + 0.85
        } else {
            1.0
        };
        scale *= 1.0 / f64::from(i32::MAX);
        for i in 0..self.nsubbands {
            self.sb_scf[i] = if i < 2 {
                0.0
            } else if i < 5 {
                ((i as f64 - 1.0) * 0.25 * 0.785 * scale) as f32
            } else {
                (0.785 * scale) as f32
            };
        }
        self.lfe_scale = (f64::from(16 << self.freq_range) * 0.000_007_826_589_4) as f32;
    }

    /// Remise à zéro des données de la trame et avancée du numéro de trame.
    fn clear_frame(&mut self) {
        self.quant_levels = [[0; SUBBANDS]; CHANNELS / 2];
        self.sb_indices = [0xFF; SUBBANDS];
        self.sec_ch_sbms = [[0; SUBBANDS]; CHANNELS / 2];
        self.sec_ch_lrms = [[0; SUBBANDS]; CHANNELS / 2];
        self.ch_pres = [0; CHANNELS];
        self.grid_1_scf = [[[0; 8]; 12]; CHANNELS];
        self.grid_2_scf = [[[0; 64]; 3]; CHANNELS];
        self.grid_3_avg = [[0; SUBBANDS - 4]; CHANNELS];
        self.grid_3_scf = [[[0; 8]; SUBBANDS - 4]; CHANNELS];
        self.grid_3_pres = [0; CHANNELS];
        self.tonal_scf = [0; 6];
        self.lfe_data = [0.0; 64];
        self.part_stereo_pres = 0;
        self.framenum = (self.framenum + 1) & 31;
        for ch in 0..self.nchannels {
            for sb in 0..self.nsubbands / 4 {
                self.part_stereo[ch][sb][0] = self.part_stereo[ch][sb][4];
                self.part_stereo[ch][sb][4] = 16;
            }
        }
        self.lpc_coeff[(self.framenum & 1) as usize] = [[[[0.0; 8]; 2]; 3]; CHANNELS];
        for group in 0..5 {
            for sf in 0..1u32 << group {
                let index = (((self.framenum << group) + sf) & 31) as usize;
                self.tonal_bounds[group][index] = [self.ntones as u16; 2];
            }
        }
    }

    /// Rend la trame analysée : `planes` reçoit les canaux de `speakers()` dans l'ordre, chacun
    /// d'au moins `frame_samples()` échantillons.
    pub(super) fn filter(&mut self, planes: &mut [Vec<f32>]) {
        let outputs = self.output_channels();
        for pair in 0..self.nchannels.div_ceil(2) {
            let ch1 = pair * 2;
            let ch2 = (ch1 + 1).min(self.nchannels - 1);
            self.decode_grid(ch1, ch2);
            self.random_ts(ch1, ch2);
            self.filter_ts(ch1, ch2);
            if ch1 != ch2 && self.part_stereo_pres & (1 << ch1) != 0 {
                self.decode_part_stereo(ch1, ch2);
            }
            if ch1 < outputs {
                self.transform_channel(ch1, &mut planes[ch1]);
            }
            if ch1 != ch2 && ch2 < outputs {
                self.transform_channel(ch2, &mut planes[ch2]);
            }
        }
        if self.has_lfe() {
            self.interpolate_lfe(&mut planes[outputs]);
        }
    }

    /// Nombre de bits pour désigner un canal parmi `nchannels_total`.
    pub(super) fn channel_bits(&self) -> u32 {
        (self.nchannels_total.max(1) - 1)
            .checked_ilog2()
            .map_or(0, |log| log + 1)
    }
}

/// Premier échantillon de la trame du couple (canal, sous-bande) dans `time_samples`.
#[inline(always)]
pub(super) fn ts_base(ch: usize, sb: usize) -> usize {
    (ch * SUBBANDS + sb) * TS_STRIDE + TIME_HISTORY
}

#[cfg(test)]
#[path = "dts_lbr_tests.rs"]
mod tests;
