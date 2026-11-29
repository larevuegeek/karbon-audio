//! Contrôles de redondance du flux (ETSI TS 102 114, annexe B) : CRC-16 CCITT, polynôme
//! x^16 + x^12 + x^5 + 1, valeur initiale 0xFFFF ; calculé sur une plage qui inclut le CRC
//! stocké, il vaut 0 si la plage est intacte. La somme de contrôle d'une trame LBR (9.4.2.6)
//! est une somme d'octets sur 16 bits. Plages des contrôles : celles du décodeur de référence
//! quand il les vérifie (option de détection d'erreurs), sinon celles de la norme.
//!
//! Un contrôle n'est appliqué que s'il figure dans `ENFORCED`, c'est-à-dire s'il n'a échoué sur
//! aucun fichier valide mesuré (`dts_crc_measure_tests`) ; les autres sont seulement comptés
//! dans les tests. Une composante dont le contrôle échoue est ignorée pour la trame (repli sur
//! la couche inférieure, `dts_frame`). Contrôles écartés :
//! - Core (HCRC, AHCRC, SICRC, OCRC, si CPF = 1) : la norme demande de ne pas appliquer le
//!   test (« The CRC value test shall not be applied ») et ne définit pas la plage couverte ;
//!   aucune trame des corpus n'a CPF = 1, aucune plage candidate ne peut donc être validée. Le XXCh de la trame Core reste repéré par la
//!   validité du CRC de son en-tête (`dts_xxch`), comme dans le décodeur de référence.
//! - Données de bande XLL (nBandDataCRCEn) : jamais présentes dans les corpus, emplacement
//!   ambigu (fin du MSB0, du LSB0, des bandes suivantes).
//! - Données auxiliaires du Core (nAUXCRC16) : ces données ne sont pas lues.

/// Contrôles connus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrcKind {
    /// En-tête du sous-flux d'extension (nCRC16ExtSSHeader), de nExtSSIndex à l'alignement.
    ExssHeader,
    /// En-tête commun XLL (nCRC16Header), après la synchronisation.
    XllHeader,
    /// En-tête d'ensemble de canaux XLL (nCRC16SubHeader).
    XllChannelSet,
    /// Table de navigation XLL.
    XllNavi,
    /// En-tête XBR (nCRC16HeaderXBR), après la synchronisation.
    XbrHeader,
    /// En-tête X96 du sous-flux (nCRC16HeaderX96), après la synchronisation.
    X96Header,
    /// En-tête d'ensemble X96 (nCRC16CheSetHeader), si bCRCPresent4ChSetHeaderX96.
    X96ChannelSet,
    /// En-tête XXCh du sous-flux (nCRC16HeaderXXCh), après la synchronisation.
    XxchHeader,
    /// En-tête d'ensemble XXCh (nCRC16HeaderChSet), si bCRCPresent4ChSetHeaderXXCh.
    XxchChannelSet,
    /// Somme de contrôle du chunk de trame LBR (identifiant LBR_ID).
    LbrFrame,
}

#[cfg(test)]
pub(super) const CRC_KINDS: usize = 10;

/// Contrôles appliqués : aucun échec sur les fichiers valides mesurés (corpus FATE, DTS-HD,
/// DTS Express et collection DTS-CD : 3,45 millions de paquets).
const ENFORCED: u32 = kind_bit(CrcKind::ExssHeader)
    | kind_bit(CrcKind::XllHeader)
    | kind_bit(CrcKind::XllChannelSet)
    | kind_bit(CrcKind::XllNavi)
    | kind_bit(CrcKind::XbrHeader)
    | kind_bit(CrcKind::X96Header)
    | kind_bit(CrcKind::X96ChannelSet)
    | kind_bit(CrcKind::XxchHeader)
    | kind_bit(CrcKind::XxchChannelSet)
    | kind_bit(CrcKind::LbrFrame);

const fn kind_bit(kind: CrcKind) -> u32 {
    1 << kind as u32
}

/// CRC de chaque octet de poids fort (table du calcul octet par octet).
const CRC_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = (byte as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};

/// CRC-16 CCITT (annexe B), valeur initiale 0xFFFF.
pub(super) fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |crc, &byte| {
        (crc << 8) ^ CRC_TABLE[usize::from((crc >> 8) as u8 ^ byte)]
    })
}

/// La plage de bits `start..end` de `data` (alignée sur l'octet, CRC final compris) est
/// intacte ; une plage mal placée ou trop courte pour porter un CRC est refusée.
pub(super) fn crc_range_valid(data: &[u8], start: usize, end: usize) -> bool {
    (start | end).is_multiple_of(8)
        && end >= start + 16
        && end <= data.len() * 8
        && crc16(&data[start / 8..end / 8]) == 0
}

/// Somme de contrôle d'un chunk de trame LBR (9.4.2.6) : somme sur 16 bits des octets de
/// l'en-tête du chunk (`header`) et des données qui suivent la somme stockée (`payload`).
pub(super) fn lbr_checksum_valid(header: &[u8], stored: u16, payload: &[u8]) -> bool {
    let sum = header
        .iter()
        .chain(payload)
        .fold(0u16, |sum, &byte| sum.wrapping_add(u16::from(byte)));
    sum == stored
}

/// Application et décompte des contrôles d'un analyseur.
#[derive(Debug, Clone)]
pub(super) struct CrcCheck {
    enforced: u32,
    /// Contrôles faits et échecs, par type (tests et mesures seulement).
    #[cfg(test)]
    pub counts: [[u64; 2]; CRC_KINDS],
}

#[cfg(test)]
thread_local! {
    /// Contrôles appliqués par les analyseurs créés sur ce fil (masque des `CrcKind`, mesures
    /// sur fichiers) ; `None` : ceux de `ENFORCED`.
    pub(super) static ENFORCED_OVERRIDE: std::cell::Cell<Option<u32>> =
        const { std::cell::Cell::new(None) };
}

impl Default for CrcCheck {
    fn default() -> Self {
        #[cfg(test)]
        let enforced = ENFORCED_OVERRIDE
            .with(|enforced| enforced.get())
            .unwrap_or(ENFORCED);
        #[cfg(not(test))]
        let enforced = ENFORCED;
        Self {
            enforced,
            #[cfg(test)]
            counts: [[0; 2]; CRC_KINDS],
        }
    }
}

impl CrcCheck {
    /// Le contrôle `kind` est-il calculé : appliqué, ou compté (tests) ?
    #[inline]
    pub(super) fn wanted(&self, kind: CrcKind) -> bool {
        cfg!(test) || self.enforced & kind_bit(kind) != 0
    }

    /// Consigne le résultat `valid` du contrôle `kind` ; faux si la composante doit être
    /// rejetée (contrôle appliqué et échoué).
    #[inline]
    pub(super) fn accept(&mut self, kind: CrcKind, valid: bool) -> bool {
        #[cfg(test)]
        {
            self.counts[kind as usize][0] += 1;
            self.counts[kind as usize][1] += u64::from(!valid);
        }
        valid || self.enforced & kind_bit(kind) == 0
    }

    /// Contrôle CRC-16 de la plage `start..end` de `data` (voir `crc_range_valid`).
    #[inline]
    pub(super) fn accept_range(
        &mut self,
        kind: CrcKind,
        data: &[u8],
        start: usize,
        end: usize,
    ) -> bool {
        if !self.wanted(kind) {
            return true;
        }
        let valid = crc_range_valid(data, start, end);
        self.accept(kind, valid)
    }

    /// Ajoute les décomptes d'un autre analyseur (mesures).
    #[cfg(test)]
    pub(super) fn add_counts(&self, total: &mut [[u64; 2]; CRC_KINDS]) {
        for (sum, count) in total.iter_mut().zip(&self.counts) {
            sum[0] += count[0];
            sum[1] += count[1];
        }
    }
}

#[cfg(test)]
#[path = "dts_crc_tests.rs"]
mod tests;
