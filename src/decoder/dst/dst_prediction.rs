//! Prédiction DST : filtre linéaire d'ordre 1 à 128 sur les bits passés du canal (±1).
//! Le coefficient k pondère le bit t−1−k : +c si ce bit vaut 1, −c sinon. Les 128 derniers
//! bits forment un état de 128 bits (bit 0 = le plus récent) ; chaque octet de cet état
//! indexe une table de 256 sommes partielles précalculées par filtre et par trame.
//! Sommes et prédiction sur 16 bits signés, avec débordement modulaire, comme la référence.

use super::dst_frame::DST_MAX_FILTER_LENGTH;

pub(crate) const DST_TABLES_PER_FILTER: usize = DST_MAX_FILTER_LENGTH / 8;

/// État initial de chaque canal en début de trame : 1010… (octets 0xAA).
pub(crate) const DST_INITIAL_STATUS: u128 = u128::from_ne_bytes([0xAA; 16]);

pub(crate) struct DstPrediction {
    /// `DST_TABLES_PER_FILTER` tables de 256 sommes par filtre.
    tables: Vec<[i16; 256]>,
    /// Tables utiles par filtre (longueur arrondie à l'octet supérieur).
    used: Vec<usize>,
}

impl DstPrediction {
    pub(crate) fn new(filters: usize) -> Self {
        Self {
            tables: vec![[0; 256]; filters * DST_TABLES_PER_FILTER],
            used: vec![0; filters],
        }
    }

    /// Précalcule le filtre `filter` à partir de ses coefficients ; les tables au-delà de sa
    /// longueur sont nulles, pour qu'une somme sur plus de tables reste juste.
    pub(crate) fn build(&mut self, filter: usize, coefficients: &[i32]) {
        let used = coefficients.len().div_ceil(8);
        let tables = &mut self.tables[filter * DST_TABLES_PER_FILTER..][..DST_TABLES_PER_FILTER];
        for table in &mut tables[used..self.used[filter].max(used)] {
            *table = [0; 256];
        }
        self.used[filter] = used;
        for (table, group) in tables.iter_mut().zip(coefficients.chunks(8)) {
            // Octet nul : tous les bits à −1 ; chaque bit à 1 ajoute 2c.
            let base: i32 = -group.iter().sum::<i32>();
            let mut sums = [0i32; 256];
            sums[0] = base;
            for byte in 1..256usize {
                let lowest = byte.trailing_zeros() as usize;
                let coefficient = group.get(lowest).copied().unwrap_or(0);
                sums[byte] = sums[byte & (byte - 1)] + 2 * coefficient;
            }
            for (entry, sum) in table.iter_mut().zip(sums) {
                *entry = sum as i16;
            }
        }
    }

    /// Les `DST_TABLES_PER_FILTER` tables du filtre `filter`.
    #[inline(always)]
    pub(crate) fn filter(&self, filter: usize) -> &[[i16; 256]] {
        &self.tables[filter * DST_TABLES_PER_FILTER..][..DST_TABLES_PER_FILTER]
    }

    /// Tables non nulles du filtre `filter`.
    pub(crate) fn used(&self, filter: usize) -> usize {
        self.used[filter]
    }
}

/// Prédiction à partir de l'état du canal, sur `N` tables connues à la compilation : boucle
/// déroulée, octets de l'état extraits par des décalages constants.
#[inline(always)]
pub(crate) fn dst_predict_fixed<const N: usize>(tables: &[[i16; 256]; N], status: u128) -> i16 {
    let mut sum = 0i32;
    for (index, table) in tables.iter().enumerate() {
        sum += i32::from(table[(status >> (8 * index)) as u8 as usize]);
    }
    sum as i16
}
