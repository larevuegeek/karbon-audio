//! Lecture des données Parametric Stereo (ISO/IEC 14496-3, 8.4.4 ps_data(), sémantique 8.5.4) :
//! en-tête, enveloppes, paramètres IID, ICC et extension IPD/OPD, codés en différence de
//! fréquence ou de temps. Une erreur désactive le PS jusqu'au prochain en-tête, comme la
//! référence (FFmpeg).

use super::aac_ps_tables::{HUFF_ICC_DF, HUFF_ICC_DT, HUFF_IID_DF0, HUFF_IID_DF1, HUFF_IID_DT0, HUFF_IID_DT1};
#[cfg(feature = "aac-ps34")]
use super::aac_ps_tables::{HUFF_IPD_DF, HUFF_IPD_DT, HUFF_OPD_DF, HUFF_OPD_DT};
use super::aac_sbr_data::huffman;
use crate::decoder::bit_reader::BitReader;

/// Enveloppes PS par trame, enveloppe ajoutée comprise.
pub(crate) const PS_MAX_ENVELOPES: usize = 5;
pub(crate) const PS_MAX_BANDS: usize = 34;
pub(crate) const PS_MAX_PHASE_BANDS: usize = 17;
/// Intervalles QMF couverts par les bornes d'enveloppes.
const QMF_SLOTS: i32 = 32;

const ENVELOPE_COUNTS: [[usize; 4]; 2] = [[0, 1, 2, 4], [1, 2, 3, 4]];
const PARAMETER_BANDS: [usize; 6] = [10, 20, 34, 10, 20, 34];
const PHASE_BANDS: [usize; 6] = [5, 11, 17, 5, 11, 17];

pub(crate) struct PsData {
    /// Un en-tête a été lu sans erreur depuis la dernière : le PS s'applique.
    pub start: bool,
    pub enable_iid: bool,
    pub enable_icc: bool,
    enable_ext: bool,
    pub enable_ipdopd: bool,
    /// Quantification fine des IID.
    pub iid_quant: bool,
    pub nr_iid_par: usize,
    pub nr_ipdopd_par: usize,
    pub nr_icc_par: usize,
    pub icc_mode: u8,
    pub num_env_old: usize,
    pub num_env: usize,
    /// Bornes des enveloppes en intervalles QMF ; [0] vaut -1.
    pub border_position: [i32; PS_MAX_ENVELOPES + 1],
    pub iid_par: [[i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
    pub icc_par: [[i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
    pub ipd_par: [[i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
    pub opd_par: [[i8; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
    pub is34bands: bool,
    pub is34bands_old: bool,
}

impl Default for PsData {
    fn default() -> Self {
        Self {
            start: false,
            enable_iid: false,
            enable_icc: false,
            enable_ext: false,
            enable_ipdopd: false,
            iid_quant: false,
            nr_iid_par: 0,
            nr_ipdopd_par: 0,
            nr_icc_par: 0,
            icc_mode: 0,
            num_env_old: 0,
            num_env: 0,
            border_position: [0; PS_MAX_ENVELOPES + 1],
            iid_par: [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
            icc_par: [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
            ipd_par: [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
            opd_par: [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES],
            is34bands: false,
            is34bands_old: false,
        }
    }
}

/// Nature du paramètre lu : contrôle des bornes et masque modulo 8 des phases.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parameter {
    Iid,
    Icc,
    Phase,
}

/// Erreur de lecture : flux incohérent ou données épuisées.
struct Invalid;

impl From<std::io::Error> for Invalid {
    fn from(_: std::io::Error) -> Self {
        Invalid
    }
}

impl PsData {
    /// Lit ps_data() sur au plus `bits_left` bits ; avance `reader` des bits consommés (de
    /// `bits_left` en cas d'erreur) et rend ce nombre.
    pub(crate) fn read(&mut self, reader: &mut BitReader<'_>, bits_left: usize) -> usize {
        let mut local = reader.clone();
        let start = local.position();
        let (header, result) = self.parse(&mut local);
        let consumed = local.position() - start;
        if result.is_ok() && consumed <= bits_left {
            if header {
                self.start = true;
            }
            let _ = reader.skip_bits(consumed);
            return consumed;
        }
        self.start = false;
        let _ = reader.skip_bits(bits_left);
        for table in [&mut self.iid_par, &mut self.icc_par, &mut self.ipd_par, &mut self.opd_par] {
            *table = [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
        }
        bits_left
    }

    fn parse(&mut self, reader: &mut BitReader<'_>) -> (bool, Result<(), Invalid>) {
        let mut header = false;
        let result = (|| -> Result<(), Invalid> {
            header = reader.read_bit()?;
            if header {
                self.enable_iid = reader.read_bit()?;
                if self.enable_iid {
                    let mode = reader.read_bits(3)? as usize;
                    if mode > 5 {
                        return Err(Invalid);
                    }
                    self.nr_iid_par = PARAMETER_BANDS[mode];
                    self.iid_quant = mode > 2;
                    self.nr_ipdopd_par = PHASE_BANDS[mode];
                }
                self.enable_icc = reader.read_bit()?;
                if self.enable_icc {
                    self.icc_mode = reader.read_bits(3)? as u8;
                    if self.icc_mode > 5 {
                        return Err(Invalid);
                    }
                    self.nr_icc_par = PARAMETER_BANDS[usize::from(self.icc_mode)];
                }
                self.enable_ext = reader.read_bit()?;
            }
            let frame_class = reader.read_bit()?;
            self.num_env_old = self.num_env;
            self.num_env = ENVELOPE_COUNTS[usize::from(frame_class)][reader.read_bits(2)? as usize];
            self.border_position[0] = -1;
            if frame_class {
                for e in 1..=self.num_env {
                    self.border_position[e] = reader.read_bits(5)? as i32;
                    if self.border_position[e] < self.border_position[e - 1] {
                        return Err(Invalid);
                    }
                }
            } else {
                let shift = self.num_env.trailing_zeros();
                for e in 1..=self.num_env {
                    self.border_position[e] = ((e as i32 * QMF_SLOTS) >> shift) - 1;
                }
            }
            if self.enable_iid {
                for e in 0..self.num_env {
                    let time = reader.read_bit()?;
                    let tree: &[[i8; 2]] = match (time, self.iid_quant) {
                        (false, false) => &HUFF_IID_DF0,
                        (false, true) => &HUFF_IID_DF1,
                        (true, false) => &HUFF_IID_DT0,
                        (true, true) => &HUFF_IID_DT1,
                    };
                    self.read_parameter(reader, Parameter::Iid, tree, e, time)?;
                }
            } else {
                self.iid_par = [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
            }
            if self.enable_icc {
                for e in 0..self.num_env {
                    let time = reader.read_bit()?;
                    let tree: &[[i8; 2]] = if time { &HUFF_ICC_DT } else { &HUFF_ICC_DF };
                    self.read_parameter(reader, Parameter::Icc, tree, e, time)?;
                }
            } else {
                self.icc_par = [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
            }
            if self.enable_ext {
                let mut count = reader.read_bits(4)? as i64;
                if count == 15 {
                    count += i64::from(reader.read_bits(8)?);
                }
                count *= 8;
                // Sans la feature `aac-ps34`, l'extension IPD/OPD est sautée comme le fait un
                // décodeur PS de base.
                #[cfg(feature = "aac-ps34")]
                while count > 7 {
                    let id = reader.read_bits(2)?;
                    let start = reader.position();
                    if id == 0 {
                        self.read_extension(reader)?;
                    }
                    count -= 2 + (reader.position() - start) as i64;
                }
                if count < 0 {
                    return Err(Invalid);
                }
                reader.skip_bits(count as usize)?;
            }
            self.fix_envelopes()?;
            self.is34bands_old = self.is34bands;
            if self.enable_iid || self.enable_icc {
                // Sans la feature `aac-ps34`, des paramètres à 34 bandes sont ramenés à 20
                // bandes (`remap`), comme le prévoit la norme pour le PS de base.
                self.is34bands = cfg!(feature = "aac-ps34")
                    && ((self.enable_iid && self.nr_iid_par == 34) || (self.enable_icc && self.nr_icc_par == 34));
            }
            if !self.enable_ipdopd {
                self.ipd_par = [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
                self.opd_par = [[0; PS_MAX_BANDS]; PS_MAX_ENVELOPES];
            }
            Ok(())
        })();
        (header, result)
    }

    /// Extension IPD/OPD (identifiant 0).
    #[cfg(feature = "aac-ps34")]
    fn read_extension(&mut self, reader: &mut BitReader<'_>) -> Result<(), Invalid> {
        self.enable_ipdopd = reader.read_bit()?;
        if self.enable_ipdopd {
            for e in 0..self.num_env {
                let time = reader.read_bit()?;
                let tree: &[[i8; 2]] = if time { &HUFF_IPD_DT } else { &HUFF_IPD_DF };
                self.read_parameter(reader, Parameter::Phase, tree, e, time)?;
                let time = reader.read_bit()?;
                let tree: &[[i8; 2]] = if time { &HUFF_OPD_DT } else { &HUFF_OPD_DF };
                self.read_opd(reader, tree, e, time)?;
            }
        }
        reader.read_bit()?; // reserved_ps
        Ok(())
    }

    #[cfg(feature = "aac-ps34")]
    fn read_opd(&mut self, reader: &mut BitReader<'_>, tree: &[[i8; 2]], e: usize, time: bool) -> Result<(), Invalid> {
        // Les OPD partagent la lecture des IPD : échange temporaire des tables.
        std::mem::swap(&mut self.ipd_par, &mut self.opd_par);
        let result = self.read_parameter(reader, Parameter::Phase, tree, e, time);
        std::mem::swap(&mut self.ipd_par, &mut self.opd_par);
        result
    }

    fn read_parameter(&mut self, reader: &mut BitReader<'_>, kind: Parameter, tree: &[[i8; 2]], e: usize, time: bool) -> Result<(), Invalid> {
        let (count, table) = match kind {
            Parameter::Iid => (self.nr_iid_par, &mut self.iid_par),
            Parameter::Icc => (self.nr_icc_par, &mut self.icc_par),
            Parameter::Phase => (self.nr_ipdopd_par, &mut self.ipd_par),
        };
        let limit = 7 + 8 * i32::from(self.iid_quant);
        let previous = if e > 0 { e - 1 } else { self.num_env_old.saturating_sub(1) };
        let mut value = 0i32;
        for b in 0..count {
            let delta = huffman(reader, tree)?;
            value = if time { i32::from(table[previous][b]) + delta } else { value + delta };
            if kind == Parameter::Phase {
                value &= 7;
            }
            table[e][b] = value as i8;
            let valid = match kind {
                Parameter::Iid => value.abs() <= limit,
                Parameter::Icc => (0..=7).contains(&value),
                Parameter::Phase => true,
            };
            if !valid {
                return Err(Invalid);
            }
        }
        Ok(())
    }

    /// Ajoute une enveloppe finale quand la dernière borne n'atteint pas la fin de la trame.
    fn fix_envelopes(&mut self) -> Result<(), Invalid> {
        if self.num_env != 0 && self.border_position[self.num_env] >= QMF_SLOTS - 1 {
            return Ok(());
        }
        let source = if self.num_env != 0 { self.num_env as isize - 1 } else { self.num_env_old as isize - 1 };
        let target = self.num_env;
        if target >= PS_MAX_ENVELOPES {
            return Err(Invalid);
        }
        if source >= 0 && source as usize != target {
            let source = source as usize;
            if self.enable_iid {
                self.iid_par[target] = self.iid_par[source];
            }
            if self.enable_icc {
                self.icc_par[target] = self.icc_par[source];
            }
            if self.enable_ipdopd {
                self.ipd_par[target] = self.ipd_par[source];
                self.opd_par[target] = self.opd_par[source];
            }
        }
        let limit = 7 + 8 * i32::from(self.iid_quant);
        if self.enable_iid && self.iid_par[target][..self.nr_iid_par].iter().any(|&value| i32::from(value).abs() > limit) {
            return Err(Invalid);
        }
        // La référence borne les ICC sur le nombre de bandes IID.
        if self.enable_icc && self.icc_par[target][..self.nr_iid_par].iter().any(|&value| !(0..=7).contains(&value)) {
            return Err(Invalid);
        }
        self.num_env += 1;
        self.border_position[self.num_env] = QMF_SLOTS - 1;
        Ok(())
    }
}
