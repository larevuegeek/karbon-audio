use super::*;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::output::sample_converter::SampleConverter;
use crate::output::{HardwareFormat, dop_pcm_rate};

const DSD64: u32 = 2_822_400;

fn dsd_block(planes: &[Vec<u8>]) -> AudioBlock<'_> {
    AudioBlock {
        spec: AudioSpec { sample_rate: DSD64, channels: planes.len() as u16, format: SampleFormat::Dsd },
        frames: planes[0].len() * 8,
        planes: AudioPlanes::Dsd(planes),
    }
}

#[test]
fn frequence_porteuse_dop() {
    assert_eq!(dop_pcm_rate(DSD64), 176_400);
    assert_eq!(dop_pcm_rate(DSD64 * 2), 352_800);
    assert_eq!(dop_pcm_rate(DSD64 * 4), 705_600);
}

#[test]
fn encode_deux_octets_par_mot_avec_marqueurs_alternes() {
    let planes = vec![vec![0xA1, 0xA2, 0xA3, 0xA4], vec![0xB1, 0xB2, 0xB3, 0xB4]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    assert_eq!(encoder.encode(&block, 0, &mut out).unwrap(), (32, 2));
    // Mot 24 bits = marqueur | premier octet | second octet, écrit en petit-boutiste.
    assert_eq!(out, [0xA2, 0xA1, 0x05, 0xB2, 0xB1, 0x05, 0xA4, 0xA3, 0xFA, 0xB4, 0xB3, 0xFA]);
}

#[test]
fn marqueurs_continus_d_un_bloc_a_l_autre() {
    let planes = vec![vec![0x11, 0x22]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(1, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 3];
    let markers: Vec<u8> = (0..5)
        .map(|_| {
            encoder.encode(&block, 0, &mut out).unwrap();
            out[2]
        })
        .collect();
    assert_eq!(markers, [0x05, 0xFA, 0x05, 0xFA, 0x05]);
    encoder.reset();
    encoder.encode(&block, 0, &mut out).unwrap();
    assert_eq!(out[2], DOP_MARKER_FIRST);
}

#[test]
fn conteneurs_32_bits() {
    let planes = vec![vec![0x12, 0x34]];
    let block = dsd_block(&planes);
    let mut out = [0; 4];
    // WASAPI : 24 utiles en haut du mot.
    DopEncoder::new(1, HardwareSample::S32Le).unwrap().encode(&block, 0, &mut out).unwrap();
    assert_eq!(out, [0x00, 0x34, 0x12, 0x05]);
    // ALSA S24_LE : 24 utiles en bas du mot.
    DopEncoder::new(1, HardwareSample::S24In32Low).unwrap().encode(&block, 0, &mut out).unwrap();
    assert_eq!(out, [0x34, 0x12, 0x05, 0x00]);
}

#[test]
fn octet_orphelin_complete_par_le_bloc_suivant() {
    let first = vec![vec![0xA1, 0xA2, 0xA3], vec![0xB1, 0xB2, 0xB3]];
    let second = vec![vec![0xA4, 0xA5, 0xA6], vec![0xB4, 0xB5, 0xB6]];
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    // 3 octets : un mot complet, le troisième attend.
    assert_eq!(encoder.encode(&dsd_block(&first), 0, &mut out).unwrap(), (24, 1));
    assert_eq!(out[..6], [0xA2, 0xA1, 0x05, 0xB2, 0xB1, 0x05]);
    // Bloc suivant : l'orphelin A3 s'apparie avec A4, puis A5 A6.
    assert_eq!(encoder.encode(&dsd_block(&second), 0, &mut out).unwrap(), (24, 2));
    assert_eq!(out, [0xA4, 0xA3, 0xFA, 0xB4, 0xB3, 0xFA, 0xA6, 0xA5, 0x05, 0xB6, 0xB5, 0x05]);
}

#[test]
fn s_arrete_quand_la_sortie_est_pleine() {
    let planes = vec![vec![1, 2, 3, 4, 5, 6]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(1, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 3];
    assert_eq!(encoder.encode(&block, 0, &mut out).unwrap(), (16, 1));
    assert_eq!(out, [2, 1, 0x05]);
    assert_eq!(encoder.encode(&block, 16, &mut out).unwrap(), (16, 1));
    assert_eq!(out, [4, 3, 0xFA]);
    assert!(encoder.encode(&block, 4, &mut out).is_err(), "décalage non aligné sur un octet");
}

#[test]
fn silence_dop_garde_les_marqueurs() {
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    encoder.silence(&mut out);
    assert_eq!(out, [0x69, 0x69, 0x05, 0x69, 0x69, 0x05, 0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
}

#[test]
fn refuse_les_conteneurs_trop_etroits() {
    assert!(DopEncoder::new(2, HardwareSample::S16Le).is_err());
    assert!(DopEncoder::new(2, HardwareSample::F32Le).is_ok());
}

/// Mot 24 bits signé lu dans une sortie S24_3LE.
fn word24(bytes: &[u8]) -> i32 {
    i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8
}

/// Générateur pseudo-aléatoire déterministe (xorshift32).
fn random_bytes(count: usize, mut state: u32) -> Vec<u8> {
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

#[test]
fn flottant_redonne_exactement_le_mot_24_bits() {
    // Mêmes données encodées en S24_3LE (référence) et en F32LE.
    let mut planes = vec![random_bytes(4096, 0x1234_5678), random_bytes(4096, 0x9ABC_DEF1)];
    // Extrêmes : octets nuls, pleins, motif de silence.
    planes[0][..6].copy_from_slice(&[0x00, 0x00, 0xFF, 0xFF, 0x69, 0x69]);
    planes[1][..6].copy_from_slice(&[0xFF, 0x00, 0x00, 0xFF, 0x69, 0x69]);
    let block = dsd_block(&planes);
    let frames = 2048;
    let mut packed = vec![0; frames * 2 * 3];
    let mut float = vec![0; frames * 2 * 4];
    let mut reference = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut encoder = DopEncoder::new(2, HardwareSample::F32Le).unwrap();
    assert_eq!(reference.encode(&block, 0, &mut packed).unwrap(), (32_768, frames));
    assert_eq!(encoder.encode(&block, 0, &mut float).unwrap(), (32_768, frames));
    let check = |packed: &[u8], float: &[u8]| {
        let mut markers = [0usize; 2];
        for (word, sample) in packed.as_chunks::<3>().0.iter().zip(float.as_chunks::<4>().0) {
            let expected = word24(word);
            let value = f32::from_le_bytes(*sample);
            // Reconversion telle que la fait le HAL vers un entier 24 bits.
            assert_eq!((value * 8_388_608.0) as i32, expected, "mot {expected:#08x}");
            assert!(value.abs() < 0.06, "amplitude inattendue : {value}");
            markers[usize::from(word[2] == DOP_MARKER_SECOND)] += 1;
            assert!(word[2] == DOP_MARKER_FIRST || word[2] == DOP_MARKER_SECOND);
        }
        assert!(markers[0] > 0 && markers[1] > 0, "les deux marqueurs sont testés");
    };
    check(&packed, &float);
    // Silence DoP.
    let mut packed = vec![0; 64 * 2 * 3];
    let mut float = vec![0; 64 * 2 * 4];
    reference.silence(&mut packed);
    encoder.silence(&mut float);
    check(&packed, &float);
}

#[test]
fn tous_les_mots_possibles_sont_exacts() {
    for marker in [DOP_MARKER_FIRST, DOP_MARKER_SECOND] {
        for first in 0..=255u8 {
            for second in 0..=255u8 {
                let expected = i32::from_le_bytes([0, second, first, marker]) >> 8;
                let value = dop_word_f32(marker, first, second);
                assert_eq!((value * 8_388_608.0) as i32, expected);
                // Changer de marqueur garde les 16 bits DSD.
                let other = if marker == DOP_MARKER_FIRST { DOP_MARKER_SECOND } else { DOP_MARKER_FIRST };
                assert_eq!(restamp_dop_f32(value, other), dop_word_f32(other, first, second));
            }
        }
    }
    assert_eq!(dop_word_f32(DSD_SILENCE, 0, 0), 0x69 as f32 / 128.0);
}

#[test]
fn convertisseur_complet_en_dop() {
    let planes = vec![vec![0xAB, 0xCD, 0xEF, 0x01]];
    let block = dsd_block(&planes);
    let format = HardwareFormat {
        sample_rate: dop_pcm_rate(DSD64),
        channels: 1,
        sample: HardwareSample::S32Le,
        valid_bits: 24,
        exclusive: true,
        bit_perfect: true,
        dop: true,
        period_frames: 2,
        buffer_frames: 2,
        note: None,
    };
    let mut converter = SampleConverter::new(block.spec, &format).unwrap();
    let mut out = [0; 8];
    assert_eq!(converter.convert(&block, 0, &mut out).unwrap(), (32, 2));
    assert_eq!(out, [0, 0xCD, 0xAB, 0x05, 0, 0x01, 0xEF, 0xFA]);
    converter.silence(&mut out);
    assert_eq!(out, [0, 0x69, 0x69, 0x05, 0, 0x69, 0x69, 0xFA]);
}
