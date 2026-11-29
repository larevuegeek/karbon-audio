//! Flux DTS Express synthétiques pour les tests : composante LBR (en-tête d'initialisation,
//! chunk de trame, facteurs d'échelle et composantes tonales du groupe 0 codés, LFE
//! éventuel) dans un sous-flux d'extension sans Core. Sans chunk de résidus, le bruit de
//! remplissage reste au plus bas (≈ 1e-8) : la sortie est déterministe à 1e-6 près.

use super::dts_lbr_tables::{
    DAMP, DPH, FST_AMP, TNL_GRP_0, TNL_GRP_1, TNL_GRP_2, TNL_GRP_3, TNL_GRP_4, TNL_SCF,
};
use super::dts_test_streams::{BitWriter, patch, seal_exss_crc};

/// Écriture de bits poids faible d'abord (chunks LBR).
#[derive(Default)]
pub(super) struct LeWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl LeWriter {
    pub(super) fn put(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> bit) & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 1 << (self.bits % 8);
            }
            self.bits += 1;
        }
    }

    /// Code de Huffman du symbole de table `symbol` (codes canoniques dans l'ordre de la
    /// table, émis poids fort d'abord).
    pub(super) fn code(&mut self, codes: &[(u8, u8)], symbol: u8) {
        let mut code = 0u64;
        for &(entry, length) in codes {
            let length = u32::from(length);
            if entry == symbol {
                let value = (code >> (32 - length)) as u32;
                for bit in (0..length).rev() {
                    self.put((value >> bit) & 1, 1);
                }
                return;
            }
            code += 1u64 << (32 - length);
        }
        panic!("symbole {symbol} absent");
    }

    /// Valeur `value` d'une table décalée de -1 (symbole value + 1).
    pub(super) fn value(&mut self, codes: &[(u8, u8)], value: u8) {
        self.code(codes, value + 1);
    }

    pub(super) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Composante tonale du groupe 0 : position en 1/32 de raie spectrale, amplitude quantifiée
/// (20 à 38), phase (3 bits).
#[derive(Debug, Clone, Copy)]
pub(super) struct TestTone {
    pub freq: u32,
    pub amp: u8,
    pub phase: u8,
}

#[derive(Debug, Clone)]
pub(super) struct LbrSpec {
    pub sample_rate_code: u8,
    pub mask: u16,
    pub flags: u8,
    pub frames: usize,
    pub tones: Vec<TestTone>,
    /// Échantillons LFE décimés codés en ADPCM 16 bits (valeur initiale), si présent.
    pub lfe: Option<i16>,
}

impl LbrSpec {
    /// Stéréo à 48 kHz, bande limitée de moitié (comme les flux Blu-ray), deux composantes.
    pub(super) fn stereo() -> Self {
        Self {
            sample_rate_code: 12,
            mask: 0x0002,
            flags: 0x08,
            frames: 8,
            tones: vec![
                TestTone {
                    freq: 32 * 5 + 8,
                    amp: 36,
                    phase: 2,
                },
                TestTone {
                    freq: 32 * 23 + 16,
                    amp: 34,
                    phase: 5,
                },
            ],
            lfe: None,
        }
    }
}

fn count_channels(mask: u16) -> u32 {
    (u32::from(mask).count_ones()) + (u32::from(mask) & 0xAE66).count_ones()
}

/// Chunk enfant : identifiant (bit de poids fort pour une longueur sur 16 bits), longueur.
fn chunk(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = if payload.len() > 255 {
        let mut header = vec![id | 0x80];
        header.extend((payload.len() as u16).to_be_bytes());
        header
    } else {
        vec![id, payload.len() as u8]
    };
    bytes.extend_from_slice(payload);
    bytes
}

/// Chunk tonal combiné avec facteurs (0x16) : facteurs 20, composantes du groupe 0
/// présentes dans tous les canaux, groupes 1 à 4 vides.
fn tonal_chunk(spec: &LbrSpec, limited_range: u32) -> Vec<u8> {
    let total = count_channels(spec.mask & !0x8);
    let channel_bits = (total.max(1) - 1).checked_ilog2().map_or(0, |log| log + 1);
    let mut writer = LeWriter::default();
    for _ in 0..6 {
        writer.put(20, 6);
    }
    let mut freq = 0u32;
    for tone in &spec.tones {
        // Écart codé : base FST_AMP[code] et code/4 bits de complément.
        let diff = tone.freq - (freq + 1) + 2;
        let code = (0..FST_AMP.len())
            .rev()
            .find(|&code| u32::from(FST_AMP[code]) <= diff)
            .unwrap();
        writer.value(&TNL_GRP_0, code as u8);
        writer.put(diff - u32::from(FST_AMP[code]), (code >> 2) as u32);
        freq = tone.freq;
        writer.put(0, channel_bits);
        writer.value(&TNL_SCF, tone.amp + 2 - limited_range as u8 - 20);
        writer.put(u32::from(tone.phase), 3);
        for _ in 1..total {
            writer.put(1, 1);
            writer.value(&DAMP, 0);
            writer.value(&DPH, 0);
        }
    }
    writer.value(&TNL_GRP_0, 0);
    for (group, codes) in [&TNL_GRP_1[..], &TNL_GRP_2, &TNL_GRP_3, &TNL_GRP_4]
        .into_iter()
        .enumerate()
    {
        for _ in 0..2 << group {
            writer.value(codes, 0);
        }
    }
    writer.into_bytes()
}

/// LFE ADPCM 16 bits : valeur initiale, pas 40, codes alternés (signal borné).
fn lfe_chunk(start: i16) -> Vec<u8> {
    let mut writer = LeWriter::default();
    writer.put(start as u16 as u32, 16);
    writer.put(40, 8);
    for i in 0..64 {
        writer.put(if i % 2 == 0 { 0x3 } else { 0xB }, 4);
    }
    let mut bytes = writer.into_bytes();
    bytes.resize(35, 0);
    bytes
}

/// Composante LBR d'une trame : en-tête d'initialisation (ou synchronisation seule).
pub(super) fn lbr_component(spec: &LbrSpec, init: bool) -> Vec<u8> {
    let freq_range = match spec.sample_rate_code {
        0 | 10 => 0,
        1 | 5 | 11 => 1,
        _ => 2,
    };
    let band_limit = match spec.flags & 0x1C {
        0x08 => 1,
        0x10 => 2,
        _ => 0,
    };
    let mut children = Vec::new();
    if let Some(start) = spec.lfe {
        children.extend(chunk(0x0A, &lfe_chunk(start)));
    }
    children.extend(chunk(0x16, &tonal_chunk(spec, freq_range - band_limit)));
    let mut bytes = vec![0x0A, 0x80, 0x19, 0x21];
    if init {
        bytes.push(2);
        bytes.push(spec.sample_rate_code);
        bytes.extend(spec.mask.to_le_bytes());
        bytes.extend([0x00, 0x08, spec.flags, 0x00]);
        bytes.extend(64_000u16.to_le_bytes());
        bytes.extend(64_000u16.to_le_bytes());
    } else {
        bytes.push(1);
    }
    bytes.push(0x86);
    bytes.extend((children.len() as u16).to_be_bytes());
    bytes.extend(children);
    bytes
}

/// Sous-flux d'extension portant `lbr` (actif unique, LBR seul).
pub(super) fn lbr_substream(lbr: &[u8]) -> Vec<u8> {
    let mut writer = BitWriter::default();
    writer.put(0x6458_2025, 32);
    writer.put(0, 8);
    writer.put(0, 2);
    writer.put(0, 1); // en-tête court : tailles sur 8 et 16 bits
    writer.put(0, 8); // taille d'en-tête (bit 43), réécrite
    writer.put(0, 16); // taille du sous-flux (bit 51), réécrite
    writer.put(1, 1); // champs statiques
    writer.put(2, 2);
    writer.put(0, 3);
    writer.put(0, 1);
    writer.put(0, 3); // une présentation
    writer.put(0, 3); // un actif
    writer.put(1, 1);
    writer.put(1, 8);
    writer.put(0, 1); // sans métadonnées de mixage
    writer.put((lbr.len() - 1) as u64, 16);
    let descriptor_at = writer.position();
    writer.put(0, 9); // taille du descripteur, réécrite
    writer.put(0, 3);
    writer.put(0, 3); // ni type, ni langue, ni texte
    writer.put(15, 5);
    writer.put(12, 4);
    writer.put(1, 8); // deux canaux
    writer.put(1, 1); // canaux = haut-parleurs
    writer.put(0, 1); // sans masque d'activité
    writer.put(0, 3);
    writer.put(0, 2); // ni DRC ni dialogue
    writer.put(2, 2); // LBR seul
    writer.put((lbr.len() - 1) as u64, 14);
    writer.put(0, 1);
    while (writer.position() - descriptor_at) % 8 != 0 {
        writer.put(0, 1);
    }
    let descriptor_size = (writer.position() - descriptor_at) / 8;
    writer.put(0, 1); // pas de Core rétrocompatible
    writer.align();
    writer.put(0, 16); // CRC, calculé ensuite
    let header_size = writer.len();
    let mut bytes = writer.into_bytes();
    patch(&mut bytes, 43, (header_size - 1) as u64, 8);
    patch(&mut bytes, 51, (header_size + lbr.len() - 1) as u64, 16);
    patch(&mut bytes, descriptor_at, (descriptor_size - 1) as u64, 9);
    seal_exss_crc(&mut bytes);
    bytes.extend_from_slice(lbr);
    bytes
}

/// Flux brut : `frames` sous-flux identiques, initialisation dans chacun (`every` = 1) ou
/// toutes les `every` trames.
pub(super) fn lbr_stream(spec: &LbrSpec, every: usize) -> Vec<u8> {
    let with_init = lbr_substream(&lbr_component(spec, true));
    let sync_only = lbr_substream(&lbr_component(spec, false));
    let mut stream = Vec::new();
    for frame in 0..spec.frames {
        stream.extend_from_slice(if frame % every == 0 {
            &with_init
        } else {
            &sync_only
        });
    }
    stream
}
