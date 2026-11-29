//! Emplacements des canaux et ordre de sortie. Les canaux codés (ordre `acmod`, LFE en
//! dernier) reçoivent un emplacement ; la sortie suit l'ordre des masques WAVE
//! (FL FR FC LFE BL BR FLC FRC BC SL SR…), comme FFmpeg. Les emplacements au-delà du
//! masque WAVE (larges, surround direct, LFE2, hauts latéraux) prennent les rangs 31 à 37.
//! Un sous-flux dépendant remplace les emplacements qu'il partage avec le flux indépendant.

pub(super) const FL: u64 = 1 << 0;
pub(super) const FR: u64 = 1 << 1;
pub(super) const FC: u64 = 1 << 2;
pub(super) const LFE: u64 = 1 << 3;
const BL: u64 = 1 << 4;
const BR: u64 = 1 << 5;
const FLC: u64 = 1 << 6;
const FRC: u64 = 1 << 7;
const BC: u64 = 1 << 8;
const SL: u64 = 1 << 9;
const SR: u64 = 1 << 10;
const TC: u64 = 1 << 11;
const TFL: u64 = 1 << 12;
const TFC: u64 = 1 << 13;
const TFR: u64 = 1 << 14;
const WL: u64 = 1 << 31;
const WR: u64 = 1 << 32;
const SDL: u64 = 1 << 33;
const SDR: u64 = 1 << 34;
const LFE2: u64 = 1 << 35;
const TSL: u64 = 1 << 36;
const TSR: u64 = 1 << 37;

/// Emplacements des canaux pleine bande par `acmod`, dans l'ordre codé (tableau 4.3).
const ACMOD_LOCATIONS: [&[u64]; 8] = [
    &[FL, FR],
    &[FC],
    &[FL, FR],
    &[FL, FC, FR],
    &[FL, FR, BC],
    &[FL, FC, FR, BC],
    &[FL, FR, SL, SR],
    &[FL, FC, FR, SL, SR],
];

/// Tableau E.1.4 : emplacements par bit de `chanmap` (bit 0 = poids fort).
const CHANMAP_LOCATIONS: [&[u64]; 16] = [
    &[FL],
    &[FC],
    &[FR],
    &[SL],
    &[SR],
    &[FLC, FRC],
    &[BL, BR],
    &[BC],
    &[TC],
    &[SDL, SDR],
    &[WL, WR],
    &[TFL, TFR],
    &[TFC],
    &[TSL, TSR],
    &[LFE2],
    &[LFE],
];

/// Emplacements des canaux codés d'un sous-flux (pleine bande puis LFE), au plus 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StreamLocations {
    pub locations: [u64; 6],
    pub count: usize,
}

impl StreamLocations {
    pub(super) fn new(acmod: u8, lfe: bool, channel_map: Option<u16>) -> Self {
        let fbw = ACMOD_LOCATIONS[usize::from(acmod & 7)];
        let total = fbw.len() + usize::from(lfe);
        let mut locations = [0u64; 6];
        if let Some(map) = channel_map {
            let mut mapped = [0u64; 24];
            let mut length = 0;
            for (bit, group) in CHANMAP_LOCATIONS.iter().enumerate() {
                if map & (0x8000 >> bit) != 0 {
                    mapped[length..length + group.len()].copy_from_slice(group);
                    length += group.len();
                }
            }
            if length == total {
                locations[..total].copy_from_slice(&mapped[..total]);
                return Self {
                    locations,
                    count: total,
                };
            }
        }
        locations[..fbw.len()].copy_from_slice(fbw);
        if lfe {
            locations[fbw.len()] = LFE;
        }
        Self {
            locations,
            count: total,
        }
    }

    pub(super) fn mask(&self) -> u64 {
        self.locations[..self.count].iter().fold(0, |mask, &location| mask | location)
    }
}

/// Rang de sortie de chaque emplacement présent dans `mask` (ordre des bits croissants).
pub(super) fn output_index(mask: u64, location: u64) -> Option<usize> {
    (mask & location != 0).then(|| (mask & (location - 1)).count_ones() as usize)
}

/// Emplacements ajoutés par le champ `chan_loc` d'une box `dec3` (tableau F.6.1, bit 0 =
/// poids faible) : paires Lc/Rc, Lrs/Rrs, Cs, Ts, Lsd/Rsd, Lw/Rw, Lvh/Rvh, Cvh, LFE2.
pub(super) fn chan_loc_mask(chan_loc: u16) -> u64 {
    const LOCATIONS: [u64; 9] = [FLC | FRC, BL | BR, BC, TC, SDL | SDR, WL | WR, TFL | TFR, TFC, LFE2];
    LOCATIONS
        .iter()
        .enumerate()
        .filter(|&(bit, _)| chan_loc & (1 << bit) != 0)
        .fold(0, |mask, (_, &location)| mask | location)
}

#[cfg(test)]
#[path = "ac3_layout_tests.rs"]
mod tests;
