//! Description d'un flux DST (DSD compressé) dans un DSDIFF : chunk `DST ` formé d'un
//! `FRTE` (nombre de trames, 75 par seconde) puis de trames `DSTF`, suivies chacune d'un
//! `DSTC` facultatif (CRC) ; index `DSTI` facultatif au niveau principal.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DstLayout {
    /// Fréquence en bits par seconde et par canal : 2 822 400 pour DSD64.
    pub sample_rate: u32,
    pub channels: u16,
    /// Nombre de trames annoncé par `FRTE`.
    pub frame_count: Option<u64>,
    /// Premier chunk contenu dans `DST ` et fin de ce chunk (bornée à la fin du fichier).
    pub frames_start: u64,
    pub frames_end: u64,
    /// Index `DSTI` : début des entrées (12 octets chacune) et nombre d'entrées.
    pub index: Option<(u64, u64)>,
}
